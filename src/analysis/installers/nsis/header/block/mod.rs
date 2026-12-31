mod r#type;

use std::{fmt, io::Cursor, ops::Index, slice};

use strum::{EnumCount, IntoEnumIterator};
pub use r#type::BlockType;
use zerocopy::{FromBytes, Immutable, KnownLayout, LE, TryFromBytes, U32, U64};

use super::super::{NsisError, entry::Entry, language::table::LanguageTable, section::Section};
use crate::read::ReadBytesExt;

#[derive(Clone, Copy, Default, FromBytes, KnownLayout, Immutable)]
#[repr(C)]
pub struct BlockHeader {
    pub offset: U64<LE>,
    num: U32<LE>,
}

impl BlockHeader {
    #[inline]
    pub const fn offset(&self) -> u64 {
        self.offset.get()
    }

    #[inline]
    pub const fn num(&self) -> u32 {
        self.num.get()
    }
}

impl fmt::Debug for BlockHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlockHeader")
            .field("offset", &self.offset())
            .field("num", &self.num())
            .finish()
    }
}

#[derive(Copy, Clone, Default, FromBytes, KnownLayout, Immutable)]
#[repr(transparent)]
pub struct BlockHeaders([BlockHeader; BlockType::COUNT]);

impl BlockHeaders {
    /// If the NSIS installer is 64-bit, the offset value in the `BlockHeader` is a u64 rather than
    /// a u32.
    pub fn read_dynamic_from_prefix(
        data: &[u8],
        is_64_bit: bool,
    ) -> Result<(Self, &[u8]), NsisError> {
        if is_64_bit {
            Self::read_from_prefix(data).map_err(NsisError::from)
        } else {
            let mut reader = Cursor::new(data);
            let mut block_headers = Self::default();
            for header in &mut block_headers {
                *header = BlockHeader {
                    offset: reader.read_t::<U32<LE>>()?.into(),
                    num: reader.read_t::<U32<LE>>()?,
                }
            }
            let mut reader_position = reader.position();
            if block_headers[BlockType::Pages].offset() == 276 {
                reader_position -= size_of::<u32>() as u64;
            }
            Ok((
                block_headers,
                &data[usize::try_from(reader_position).unwrap_or_default()..],
            ))
        }
    }

    /// Returns the data of a block, or an empty slice if the block's offsets are out of bounds.
    fn get<'data>(&self, data: &'data [u8], block_type: BlockType) -> &'data [u8] {
        let Ok(start) = usize::try_from(self[block_type].offset()) else {
            return &[];
        };
        let end = self
            .iter()
            .skip(block_type as usize + 1)
            .find(|block_header| block_header.offset > U64::ZERO)
            .map_or(Ok(start), |block| usize::try_from(block.offset()));
        end.ok()
            .and_then(|end| data.get(start..end))
            .unwrap_or_default()
    }

    /// Returns the pages block.
    pub fn pages_block<'data>(&self, data: &'data [u8]) -> &'data [u8] {
        self.get(data, BlockType::Pages)
    }

    /// Returns the sections block.
    fn sections_block<'data>(&self, data: &'data [u8]) -> &'data [u8] {
        self.get(data, BlockType::Sections)
    }

    pub fn sections<'data>(&self, data: &'data [u8]) -> impl Iterator<Item = &'data Section> {
        let sections = self.sections_block(data);
        let section_size = sections
            .len()
            .checked_div(self[BlockType::Sections].num() as usize)
            .unwrap_or_default();
        // `chunks_exact` panics on a chunk size of 0, which happens if there are no sections or
        // the block is smaller than the declared number of sections
        sections
            .chunks_exact(section_size.max(1))
            .filter(move |_| section_size != 0)
            .flat_map(Section::ref_from_bytes)
    }

    /// Returns the entries block.
    fn entries_block<'data>(&self, data: &'data [u8]) -> &'data [u8] {
        self.get(data, BlockType::Entries)
    }

    /// Returns a slice of [`Entry`] from the entries block.
    pub fn entries<'data>(&self, data: &'data [u8]) -> Result<&'data [Entry], NsisError> {
        <[Entry]>::try_ref_from_bytes(self.entries_block(data))
            .map_err(|error| NsisError::ZeroCopy(error.to_string()))
    }

    /// Returns the strings block.
    pub fn strings_block<'data>(&self, data: &'data [u8]) -> &'data [u8] {
        self.get(data, BlockType::Strings)
    }

    /// Returns the language table block.
    pub fn language_table_block<'data>(&self, data: &'data [u8]) -> &'data [u8] {
        self.get(data, BlockType::LangTables)
    }

    /// Returns an iterator of [`LanguageTable`] in the language table block.
    pub fn language_tables<'data>(
        &self,
        data: &'data [u8],
    ) -> impl Iterator<Item = &'data LanguageTable> {
        let language_table_block = self.language_table_block(data);

        // This should match the language table size defined in the NSIS header, but calculating it
        // manually covers the case when the defined language table size is 0 or -1.
        let language_table_size = language_table_block
            .len()
            .checked_div(self[BlockType::LangTables].num() as usize)
            .unwrap_or(language_table_block.len());

        // `chunks_exact` panics on a chunk size of 0, which happens if the block is empty
        language_table_block
            .chunks_exact(language_table_size.max(1))
            .filter(move |_| language_table_size != 0)
            .flat_map(LanguageTable::ref_from_bytes)
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = &BlockHeader> {
        self.into_iter()
    }

    #[inline]
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut BlockHeader> {
        self.into_iter()
    }
}

impl fmt::Debug for BlockHeaders {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct NamedBlockHeader {
            r#type: BlockType,
            block_header: BlockHeader,
        }

        impl fmt::Debug for NamedBlockHeader {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(self.r#type.as_str())
                    .field("offset", &self.block_header.offset())
                    .field("num", &self.block_header.num())
                    .finish()
            }
        }

        f.debug_list()
            .entries(
                BlockType::iter()
                    .zip(self.iter())
                    .map(|(r#type, &block_header)| NamedBlockHeader {
                        r#type,
                        block_header,
                    }),
            )
            .finish()
    }
}

impl Index<BlockType> for BlockHeaders {
    type Output = BlockHeader;

    fn index(&self, index: BlockType) -> &Self::Output {
        self.0.index(index as usize)
    }
}

impl<'a> IntoIterator for &'a BlockHeaders {
    type Item = &'a BlockHeader;

    type IntoIter = slice::Iter<'a, BlockHeader>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a> IntoIterator for &'a mut BlockHeaders {
    type Item = &'a mut BlockHeader;

    type IntoIter = slice::IterMut<'a, BlockHeader>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use zerocopy::{U32, U64};

    use super::{BlockHeader, BlockHeaders, BlockType};

    /// Builds block headers from `(block type, offset, num)` triples.
    fn headers(blocks: &[(BlockType, u64, u32)]) -> BlockHeaders {
        let mut headers = BlockHeaders::default();
        for &(block_type, offset, num) in blocks {
            headers.0[block_type as usize] = BlockHeader {
                offset: U64::new(offset),
                num: U32::new(num),
            };
        }
        headers
    }

    #[test]
    fn get_in_bounds() {
        let data = [0, 1, 2, 3, 4, 5, 6, 7];
        let headers = headers(&[(BlockType::Strings, 2, 0), (BlockType::LangTables, 5, 0)]);
        assert_eq!(headers.strings_block(&data), &[2, 3, 4]);
    }

    #[rstest]
    #[case::end_past_data(2, 100)]
    #[case::start_past_data(100, 200)]
    #[case::start_after_end(6, 3)]
    fn get_out_of_bounds_is_empty(#[case] start: u64, #[case] end: u64) {
        let data = [0; 8];
        let headers = headers(&[
            (BlockType::Strings, start, 0),
            (BlockType::LangTables, end, 0),
        ]);
        assert!(headers.strings_block(&data).is_empty());
    }

    #[test]
    fn zero_sections_does_not_panic() {
        let data = [0; 64];
        let headers = headers(&[(BlockType::Sections, 8, 0), (BlockType::Entries, 32, 0)]);
        assert_eq!(headers.sections(&data).count(), 0);
    }

    #[test]
    fn more_sections_than_bytes_does_not_panic() {
        let data = [0; 64];
        let headers = headers(&[(BlockType::Sections, 8, 100), (BlockType::Entries, 16, 0)]);
        assert_eq!(headers.sections(&data).count(), 0);
    }

    #[test]
    fn empty_language_table_block_does_not_panic() {
        let data = [0; 64];
        let headers = headers(&[(BlockType::LangTables, 8, 1), (BlockType::CtlColors, 8, 0)]);
        assert_eq!(headers.language_tables(&data).count(), 0);
    }
}
