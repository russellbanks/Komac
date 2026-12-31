use std::io::{Read, Result, Seek};

use bzip2::read::BzDecoder;
use flate2::{Decompress, read::ZlibDecoder};
use lzma_rust2::LzmaReader;

use super::{Compression, LzmaStreamHeader};
use crate::read::ReadBytesExt;

pub enum Decoder<R: Read + Seek> {
    Lzma(Box<LzmaReader<R>>),
    BZip2(BzDecoder<R>),
    Zlib(ZlibDecoder<R>),
    None(R),
}

impl<R: Read + Seek> Decoder<R> {
    /// Creates a new decoder from a reader that is positioned at the start of the compressed data.
    pub fn new(mut reader: R, compression: Compression) -> Result<Self> {
        Ok(match compression {
            Compression::Lzma(_) => {
                let header = reader.read_t::<LzmaStreamHeader>()?;
                Self::new_lzma1(reader, header)?
            }
            Compression::BZip2 => Self::BZip2(BzDecoder::new(reader)),
            Compression::Zlib => Self::Zlib(ZlibDecoder::new_with_decompress(
                reader,
                Decompress::new(false),
            )),
            Compression::None => Self::None(reader),
        })
    }

    /// Creates a new LZMA1 decoder from a reader and an [`LzmaStreamHeader`].
    fn new_lzma1(reader: R, header: LzmaStreamHeader) -> lzma_rust2::Result<Self> {
        LzmaReader::new_with_props(
            reader,
            u64::MAX,
            header.props(),
            header.dictionary_size(),
            None,
        )
        .map(|reader| Self::Lzma(Box::new(reader)))
    }
}

impl<R: Read + Seek> Decoder<R> {
    pub fn into_inner(self) -> R {
        match self {
            Self::Lzma(reader) => reader.into_inner(),
            Self::BZip2(reader) => reader.into_inner(),
            Self::Zlib(reader) => reader.into_inner(),
            Self::None(reader) => reader,
        }
    }
}

impl<R: Read + Seek> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match self {
            Self::Lzma(reader) => reader.read(buf),
            Self::BZip2(reader) => reader.read(buf),
            Self::Zlib(reader) => reader.read(buf),
            Self::None(reader) => reader.read(buf),
        }
    }
}
