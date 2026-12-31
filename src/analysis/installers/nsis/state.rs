use std::{collections::HashMap, iter};

use indexmap::IndexSet;
use indicatif::HumanCount;
use itertools::Either;
use tracing::{Level, debug, debug_span, level_enabled, subscriber::NoSubscriber};
use zerocopy::{FromBytes, I32, LE, U16};

use super::{
    Variables,
    entry::{
        Entry, EntryError, ExecFlags,
        plugin::{Commands, MockCaller},
    },
};
use crate::analysis::installers::nsis::{
    NsisError,
    file_system::FileSystem,
    header::Header,
    language::table::LanguageTable,
    registry::Registry,
    strings::{NsisChar, NsisCow, NsisStr, NsisString, code::NsCode, shell::Shell, var::NsVar},
    version::NsisVersion,
};

/// The maximum number of entries that can be executed within a single code segment before it is
/// considered to be an infinite loop.
pub const MAX_EXECUTED_ENTRIES: usize = 1 << 20;

/// The number of times an entry is logged within a single code segment before further executions
/// of it (such as the iterations of a loop) are no longer logged.
const MAX_LOGGED_EXECUTIONS: u16 = 3;

/// The maximum number of functions that can be called from within each other before it is
/// considered to be an infinite loop. Each one uses some of the stack, which would otherwise
/// overflow.
const MAX_CALL_DEPTH: usize = 128;

pub struct NsisState<'data> {
    pub str_block: &'data [u8],
    entries: &'data [Entry],
    pub language_table: &'data LanguageTable,
    pub stack: Vec<NsisCow<'data>>,
    pub variables: Variables<'data>,
    pub registry: Registry,
    pub file_system: FileSystem,
    pub exec_flags: ExecFlags,
    pub last_used_exec_flags: ExecFlags,
    pub status_up_hack: I32<LE>,
    pub mock_caller: MockCaller,
    pub commands: Commands,
    /// The number of entries that have been executed.
    pub executed_entries: usize,
    /// Whether the installer quit without registering the app, after running a command. If no
    /// commands were run, their exit codes can't have caused it to quit.
    pub quit_early: bool,
    /// The names of extracted files that depend on variables, by the offset of the name and the
    /// position of the file's data.
    extracted_names: HashMap<(i32, i32), IndexSet<NsisString>>,
    /// The number of functions that are currently being executed.
    call_depth: usize,
    version: NsisVersion,
}

/// A file that a script can extract.
pub struct ExtractableFile<'a> {
    pub name: NsisCow<'a>,
    /// The position of the file's data in the installer.
    pub position: u64,
    /// Whether the name could be different, as it depends on a variable and the file wasn't
    /// extracted.
    pub is_name_uncertain: bool,
}

impl<'data> NsisState<'data> {
    pub fn new(
        data: &'data [u8],
        header: &Header,
        manifest: Option<&str>,
    ) -> Result<Self, NsisError> {
        let mut state = Self {
            str_block: header.blocks().strings_block(data),
            entries: header.blocks().entries(data)?,
            language_table: LanguageTable::primary_language(data, header.blocks())?,
            stack: Vec::new(),
            variables: Variables::new(),
            registry: Registry::new(),
            file_system: FileSystem::new(),
            exec_flags: ExecFlags::new(),
            last_used_exec_flags: ExecFlags::new(),
            status_up_hack: I32::ZERO,
            mock_caller: MockCaller::new(),
            commands: Commands::default(),
            executed_entries: 0,
            quit_early: false,
            extracted_names: HashMap::new(),
            call_depth: 0,
            version: NsisVersion::default(),
        };

        state.version = manifest
            .and_then(NsisVersion::from_manifest)
            .or_else(|| NsisVersion::from_branding_text(&state))
            .unwrap_or_else(|| NsisVersion::detect(state.str_block));

        debug!(version = %state.version);

        // The install directory must be read after the version is determined; `get_string` depends on it
        if let Some(install_directory_ptr) = header.install_directory() {
            let install_dir = state.get_string(install_directory_ptr);
            debug!(%install_dir);
            state.variables.insert_install_dir(install_dir);
        }

        Ok(state)
    }

    /// Returns the version of the NSIS executable.
    #[must_use]
    #[inline]
    pub const fn version(&self) -> NsisVersion {
        self.version
    }

    /// Returns `true` if the NSIS executable is Unicode, `false` otherwise.
    #[must_use]
    #[inline]
    pub fn is_unicode(&self) -> bool {
        // The strings block starts with a UTF-16 null byte if it is Unicode
        self.str_block.starts_with(b"\0\0")
    }

    /// Encodes a UTF-8 string in this executable's native string encoding.
    #[must_use]
    pub fn encode(&self, string: &str) -> NsisString {
        NsisString::from_str(string, self.is_unicode())
    }

    #[inline]
    pub const fn is_park(&self) -> bool {
        self.version.is_park()
    }

    /// Returns `true` if the NSIS executable is portable.
    ///
    /// <https://www.electron.build/nsis.html#portable>
    pub fn is_portable(&self) -> bool {
        const PORTABLE_EXECUTABLE_DIR: &str = "PORTABLE_EXECUTABLE_DIR";
        const PORTABLE_EXECUTABLE_FILE: &str = "PORTABLE_EXECUTABLE_FILE";
        const PORTABLE_EXECUTABLE_APP_FILENAME: &str = "PORTABLE_EXECUTABLE_APP_FILENAME";
        const PORTABLE_ENVIRONMENT_VARIABLES: [&str; 3] = [
            PORTABLE_EXECUTABLE_DIR,
            PORTABLE_EXECUTABLE_FILE,
            PORTABLE_EXECUTABLE_APP_FILENAME,
        ];

        self.mock_caller
            .kernel32()
            .environment_variables()
            .keys()
            .any(|key| PORTABLE_ENVIRONMENT_VARIABLES.contains(&&**key))
    }

    /// Returns the bytes of the string at `relative_offset` in the strings block, without
    /// substituting anything. A negative offset refers to a string in the language table.
    fn string_bytes(&self, relative_offset: i32) -> Option<&'data [u8]> {
        let unicode = self.is_unicode();

        // Double the offset if the string is Unicode as each character will be 2 bytes
        let offset = if relative_offset.is_negative() {
            // A negative offset means it's a language string from the language table
            self.language_table
                .string_offset((relative_offset + 1).unsigned_abs() as usize)?
                .unsigned_abs() as usize
        } else {
            relative_offset.unsigned_abs() as usize
        } * (usize::from(unicode) + 1);

        let offset_slice = self.str_block.get(offset..)?;

        // Get the index of the null byte at the end of the string
        let string_end_index = if unicode {
            let (chunks, _remainder) = offset_slice.as_chunks();
            chunks
                .iter()
                .position(|chunk| chunk == b"\0\0")
                .map(|index| index * size_of::<u16>())
        } else {
            memchr::memchr(0, offset_slice)
        }
        // An unterminated Unicode string may end with a dangling byte, so only take whole
        // UTF-16 code units
        .unwrap_or(if unicode {
            offset_slice.len() & !1
        } else {
            offset_slice.len()
        });

        Some(&offset_slice[..string_end_index])
    }

    /// Resolves the string at `relative_offset` in the strings block, substituting any variables,
    /// shell folders, and language strings it references. A negative offset refers to a string in
    /// the language table. The string is borrowed from the strings block when it needs no
    /// substitution, and is `$ERROR` if the offset is invalid.
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Truncating u16 as u8 is intentional"
    )]
    pub fn get_string(&self, relative_offset: i32) -> NsisCow<'data> {
        // The strings block starts with a UTF-16 null byte if it is Unicode
        let unicode = self.is_unicode();

        let Some(string_bytes) = self.string_bytes(relative_offset) else {
            return NsisCow::Borrowed(NsisStr::error());
        };

        let string_chars = if unicode {
            let Ok(chars) = <[U16<LE>]>::ref_from_bytes(string_bytes) else {
                return NsisCow::Borrowed(NsisStr::error());
            };
            Either::Left(chars)
        } else {
            Either::Right(string_bytes)
        };

        // NSIS Park (the Unicode fork of NSIS 2.45-2.46) uses different special codes that aren't
        // supported yet. Return the raw string rather than misinterpreting its characters as
        // NSIS 2 codes.
        if self.is_park() {
            return NsisCow::Borrowed(NsisStr::from_bytes(string_bytes, unicode));
        }

        // Check whether the string contains any special characters that need to be decoded
        let contains_code = match string_chars {
            Either::Left(chars) => chars
                .iter()
                .any(|char| NsCode::is_code(char.get(), self.version)),
            Either::Right(bytes) => bytes
                .iter()
                .any(|&char| NsCode::is_code(char, self.version)),
        };

        // If the string doesn't have any special characters, we can just decode it normally
        if !contains_code {
            return NsisCow::Borrowed(NsisStr::from_bytes(string_bytes, unicode));
        }

        // Create an iterator of characters represented as an unsigned 16-bit integer
        let mut characters = string_chars
            .map_left(|chars| chars.iter().copied().map(U16::get))
            .map_right(|bytes| bytes.iter().copied().map(u16::from));

        let mut buf = NsisString::new(unicode);

        while let Some(mut current) = characters.next() {
            if let Some(code) = NsCode::try_new_with_version(current, self.version) {
                let Some(next) = characters.next() else {
                    break;
                };
                if !code.is_skip() {
                    let special_char = if unicode {
                        next
                    } else {
                        let Some(next_next) = characters.next() else {
                            break;
                        };
                        u16::from_le_bytes([next as u8, next_next as u8])
                    };
                    if code.is_shell() {
                        Shell::resolve(&mut buf, self, special_char);
                    } else {
                        let index = usize::from(decode_number_from_char(special_char));
                        if code.is_var() {
                            NsVar::resolve(&mut buf, index, &self.variables, self.version);
                        } else if code.is_lang()
                            && let Some(offset) = self.language_table.string_offset(index)
                        {
                            buf.push_nsis_str(self.get_string(offset).as_nsis_str());
                        }
                    }
                    continue;
                }
                current = next;
            }
            buf.push(if unicode {
                NsisChar::Wide(U16::new(current))
            } else {
                NsisChar::Ansi(current as u8)
            });
        }

        NsisCow::Owned(buf)
    }

    /// Resolves the string at `relative_offset` and parses it as a decimal integer, or as
    /// hexadecimal if it starts with `0x`. Returns `0` if the string is not a valid integer.
    pub fn get_int(&self, relative_offset: i32) -> i32 {
        const HEX_START: &str = "0x";

        let string = self.get_string(relative_offset);
        let mut value = string.as_nsis_str();

        let radix = if value.starts_with_ignore_ascii_case(HEX_START) {
            value = value.slice(HEX_START.len()..value.len());
            16
        } else {
            10
        };

        value.parse_int(radix).unwrap_or_default()
    }

    /// Records the name that a file was extracted with, as variables in it can change afterwards.
    pub fn record_extracted_name(&mut self, offset: i32, position: i32, name: NsisCow) {
        // A borrowed name doesn't have any variables, so it can be resolved at any time
        if let NsisCow::Owned(name) = name {
            self.extracted_names
                .entry((offset, position))
                .or_default()
                .insert(name);
        }
    }

    /// Returns every file that the script can extract.
    ///
    /// This includes files that were deleted afterwards and files in branches that weren't
    /// executed, such as those for other architectures. A file is returned for each of its names if
    /// it was extracted repeatedly with different ones.
    pub fn extractable_files(&self) -> impl Iterator<Item = ExtractableFile<'_>> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::ExtractFile { name, position, .. } => Some((name.get(), position.get())),
                _ => None,
            })
            .flat_map(|(offset, position)| {
                let names = self.extracted_names.get(&(offset, position));
                let is_name_uncertain = names.is_none() && self.is_file_name_variable(offset);

                names
                    .map_or_else(
                        || Either::Left(iter::once(self.get_string(offset))),
                        |names| Either::Right(names.iter().map(|name| name.as_nsis_str().into())),
                    )
                    .map(move |name| ExtractableFile {
                        name,
                        position: position.unsigned_abs().into(),
                        is_name_uncertain,
                    })
            })
    }

    /// Returns `true` if the file name in the path at `relative_offset` depends on a variable,
    /// rather than only the directory.
    fn is_file_name_variable(&self, relative_offset: i32) -> bool {
        self.string_bytes(relative_offset).is_some_and(|bytes| {
            NsisStr::from_bytes(bytes, self.is_unicode())
                .code_units()
                .map(|char| match char {
                    NsisChar::Ansi(char) => u16::from(char),
                    NsisChar::Wide(char) => char.get(),
                })
                .rev()
                .take_while(|&char| char != u16::from(b'\\'))
                .any(|char| {
                    NsCode::try_new_with_version(char, self.version).is_some_and(NsCode::is_var)
                })
        })
    }

    /// Executes an entry, and the function that it calls if it is [`Entry::Call`].
    ///
    /// The function isn't called by [`Entry::execute`], as that uses a lot more of the stack.
    ///
    /// The caller continues even if the function quits, as the reason that it quit might not be
    /// simulated.
    fn execute_entry(&mut self, entry: Entry) -> Result<i32, EntryError> {
        let next_address = entry.execute(self)?;

        if let Entry::Call { address } = entry {
            if self.call_depth == MAX_CALL_DEPTH {
                return Err(EntryError::InfiniteLoop);
            }

            self.call_depth += 1;
            let result = self.execute_code_segment(self.resolve_address(address.get()) - 1);
            self.call_depth -= 1;
            result?;
        }

        Ok(next_address)
    }

    /// Execute a NSIS code section.
    ///
    /// <https://github.com/NSIS-Dev/nsis/blob/v311/Source/exehead/exec.c#L79>
    pub fn execute_code_segment(&mut self, mut position: i32) -> Result<Entry, EntryError> {
        // Reset file system directory to root
        self.file_system.set_root();

        // Create a watchdog counter to detect infinite loops
        let mut watchdog_counter = 0;

        // Bounded loops in real installers (e.g. scanning thousands of bytes of a file) can execute
        // far more entries than the script contains, so allow a generous number of executed
        // entries before treating the segment as an infinite loop
        let infinite_loop_threshold = MAX_EXECUTED_ENTRIES;

        // Track how many times each entry has been executed so that repeated loop iterations
        // don't flood the debug logs
        let mut execution_counts = HashMap::<usize, u16>::new();
        let mut suppressed_entries = 0usize;

        while let Ok(index) = usize::try_from(position) {
            // A jump past the end of the script comes from a malformed or misread installer
            let Some(&entry) = self.entries.get(index) else {
                return Err(EntryError::Invalid);
            };

            self.executed_entries += 1;

            let suppress_logs = level_enabled!(Level::DEBUG) && {
                let count = execution_counts.entry(index).or_default();
                *count = count.saturating_add(1);
                *count > MAX_LOGGED_EXECUTIONS
            };

            let address = if suppress_logs {
                suppressed_entries += 1;
                tracing::subscriber::with_default(NoSubscriber::new(), || {
                    self.execute_entry(entry)
                })?
            } else {
                if suppressed_entries != 0 {
                    debug!(
                        "Suppressed logs for {} repeated loop entries",
                        HumanCount(suppressed_entries as u64)
                    );
                    suppressed_entries = 0;
                }

                let span = debug_span!("", "{}", index + 1);
                let _enter = span.enter();

                self.execute_entry(entry)?
            };

            if matches!(entry, Entry::Quit) {
                self.quit_early |=
                    self.registry.display_name().is_none() && !self.commands.is_empty();
            }

            if matches!(entry, Entry::Return | Entry::Quit) {
                return Ok(entry);
            }

            if watchdog_counter >= infinite_loop_threshold {
                return Err(EntryError::InfiniteLoop);
            }

            let resolved_address = self.resolve_address(address);
            if resolved_address == 0 {
                position += 1;
            } else {
                position = resolved_address - 1; // -1 because addresses are encoded as +1
            }

            watchdog_counter += 1;
        }

        Ok(Entry::Return)
    }

    /// Resolves a jump address. A negative address refers to a variable that holds the address as a
    /// decimal integer. As in NSIS, an unset or non-numeric variable resolves to 0 (no jump).
    ///
    /// <https://github.com/NSIS-Dev/nsis/blob/v311/Source/exehead/exec.c#L68>
    pub fn resolve_address(&self, address: i32) -> i32 {
        if address.is_negative() {
            self.variables
                .get(&((address.unsigned_abs() - 1) as usize))
                .and_then(|address| address.parse_int(10))
                .unwrap_or_default()
        } else {
            address
        }
    }
}

const fn decode_number_from_char(mut char: u16) -> u16 {
    const ASCII_MASK: u16 = u16::from_le_bytes([u8::MAX >> 1; size_of::<u16>()]);

    // Convert each byte into ASCII value range (0x00 - 0x7F)
    char &= ASCII_MASK;
    let le_bytes = char.to_le_bytes();
    le_bytes[0] as u16 | ((le_bytes[1] as u16) << 7)
}
