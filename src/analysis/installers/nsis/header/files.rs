use std::{
    io,
    io::{Read, Seek, SeekFrom, Take},
};

use zerocopy::LE;

use super::{Compression, Decoder, IS_COMPRESSED_MASK};
use crate::read::ReadBytesExt;

/// The files stored in an NSIS installer, which come after its header.
pub struct Files<R: Read + Seek> {
    /// A decoder positioned at the end of the header.
    decoder: Decoder<R>,
    compression: Compression,
    is_solid: bool,
    /// The offset of the first file in the reader if the installer is not solid.
    offset: u64,
}

impl<R: Read + Seek> Files<R> {
    pub(super) const fn new(
        decoder: Decoder<R>,
        compression: Compression,
        is_solid: bool,
        offset: u64,
    ) -> Self {
        Self {
            decoder,
            compression,
            is_solid,
            offset,
        }
    }

    /// Returns a reader for the decompressed contents of the file at `position`.
    ///
    /// Each file is prefixed with its size. If the installer is solid, the header and files are
    /// compressed as a single stream, so `position` is relative to the end of the decompressed
    /// header. Otherwise, each file is compressed separately, or not at all if the most significant
    /// bit of the size is unset.
    pub fn read(self, position: u64) -> io::Result<Take<Decoder<R>>> {
        let mut decoder = self.decoder;

        if self.is_solid {
            io::copy(&mut decoder.by_ref().take(position), &mut io::sink())?;
            let size = decoder.read_u32::<LE>()?;
            return Ok(decoder.take(size.into()));
        }

        let mut reader = decoder.into_inner();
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
