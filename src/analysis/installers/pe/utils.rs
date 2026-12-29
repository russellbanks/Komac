use std::{io, io::Read};

use zerocopy::LE;

use super::{DosHeader, Signature};
use crate::read::ReadBytesExt;

/// Returns the machine value from a PE executable reader, or an error if it isn't a PE executable.
///
/// The reader's cursor is expected to be at the start of the executable.
/// This function does not require the underlying reader to implement [`Seek`], instead seeking
/// forward by reading data into the [void].
///
/// [`Seek`]: io::Seek
/// [void]: io::Sink
pub fn machine_from_exe_reader<R>(mut reader: R) -> io::Result<u16>
where
    R: Read,
{
    let dos_header = DosHeader::try_read_from_io(&mut reader)?;

    let Some(read_count) =
        u64::from(dos_header.pe_pointer()).checked_sub(size_of::<DosHeader>() as u64)
    else {
        return Err(io::Error::other("Invalid PE offset"));
    };

    // Seek to PE header
    io::copy(&mut reader.by_ref().take(read_count), &mut io::sink())?;

    let _signature = Signature::try_read_from(&mut reader)?;

    reader.read_u16::<LE>()
}
