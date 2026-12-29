use std::{
    io,
    io::{Read, Seek, SeekFrom, Take},
};

use zerocopy::LE;

use super::{Compression, Decoder, IS_COMPRESSED_MASK};
use crate::read::ReadBytesExt;

/// The files stored in an NSIS installer, which come after its header.
pub struct Files<R: Read + Seek> {
    reader: R,
    compression: Compression,
    /// The offset of the compressed stream if the installer is solid, or of the first file if not.
    offset: u64,
    /// The size of the header in the compressed stream, or `None` if the installer is not solid.
    solid_header_size: Option<u64>,
}

impl<R: Read + Seek> Files<R> {
    pub(super) const fn new(
        reader: R,
        compression: Compression,
        offset: u64,
        solid_header_size: Option<u64>,
    ) -> Self {
        Self {
            reader,
            compression,
            offset,
            solid_header_size,
        }
    }

    /// Returns a reader for the decompressed contents of the file at `position`.
    ///
    /// Each file is prefixed with its size. If the installer is solid, the header and files are
    /// compressed as a single stream, so `position` is relative to the end of the decompressed
    /// header. Otherwise, each file is compressed separately, or not at all if the most significant
    /// bit of the size is unset.
    pub fn read(&mut self, position: u64) -> io::Result<Take<Decoder<&mut R>>> {
        let reader = &mut self.reader;

        if let Some(header_size) = self.solid_header_size {
            reader.seek(SeekFrom::Start(self.offset))?;
            let mut decoder = Decoder::new(reader, self.compression)?;
            io::copy(
                &mut decoder.by_ref().take(header_size + position),
                &mut io::sink(),
            )?;
            let size = decoder.read_u32::<LE>()?;
            return Ok(decoder.take(size.into()));
        }

        reader.seek(SeekFrom::Start(self.offset + position))?;
        let size = reader.read_u32::<LE>()?;

        if size & IS_COMPRESSED_MASK == 0 {
            return Ok(Decoder::None(reader).take(size.into()));
        }

        if let Compression::Lzma(has_filter_byte) = self.compression {
            reader.seek_relative(has_filter_byte.into())?;
        }

        // The size is of the compressed data, so rely on the decoder to find the end of the file
        Ok(Decoder::new(reader, self.compression)?.take(u64::MAX))
    }
}
