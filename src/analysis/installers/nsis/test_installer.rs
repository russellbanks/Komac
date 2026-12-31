//! Builds minimal NSIS installers to test against.

use std::io::{Cursor, Write};

use flate2::write::DeflateEncoder;
use lzma_rust2::{LzmaOptions, LzmaWriter};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

use super::{entry::DelFlags, header::Compression};
use crate::analysis::installers::pe::IMAGE_FILE_MACHINE_I386;

/// The value of a jump, string or flag operand that has no effect.
const NONE: i32 = 0;

/// `$0` in a string, which is the code for a variable followed by its encoded index.
pub const VARIABLE_0: &[u8] = b"\x03\x80\x80";

/// An NSIS installer with a single section and a 32-bit stub.
pub struct TestInstaller {
    compression: Compression,
    is_solid: bool,
    strings: Vec<u8>,
    entries: Vec<[i32; 7]>,
    data: Vec<u8>,
    code_on_init: i32,
}

impl TestInstaller {
    pub const APP_NAME: &str = "Test App";

    /// The offset of [`Self::APP_NAME`] in the strings block, which starts with an empty string.
    const APP_NAME_OFFSET: i32 = 1;

    pub fn new(compression: Compression, is_solid: bool) -> Self {
        let mut installer = Self {
            compression,
            is_solid,
            strings: vec![0],
            entries: Vec::new(),
            data: Vec::new(),
            code_on_init: -1,
        };
        assert_eq!(installer.string(Self::APP_NAME), Self::APP_NAME_OFFSET);
        installer
    }

    /// Adds a string to the strings block, returning its offset.
    fn string(&mut self, string: impl AsRef<[u8]>) -> i32 {
        let offset = self.strings.len();
        self.strings.extend(string.as_ref());
        self.strings.push(0);
        i32::try_from(offset).unwrap()
    }

    fn entry(&mut self, opcode: i32, operands: [i32; 6]) {
        let mut entry = [opcode; 7];
        entry[1..].copy_from_slice(&operands);
        self.entries.push(entry);
    }

    /// `Push "string"`
    pub fn push(&mut self, string: &str) {
        let string = self.string(string);
        self.entry(31, [string, 0, 0, 0, 0, 0]);
    }

    /// `Pop $0`
    pub fn pop_to_0(&mut self) {
        self.entry(31, [0, 1, 0, 0, 0, 0]);
    }

    /// `StrCmp $0 "string" +2` followed by `Abort`
    pub fn abort_unless_0_equals(&mut self, string: &str) {
        let variable = self.string(VARIABLE_0);
        let string = self.string(string);
        // Jump addresses are encoded as the index of the entry + 1
        let after_abort = i32::try_from(self.entries.len()).unwrap() + 3;
        self.entry(26, [variable, string, after_abort, NONE, 0, 0]);
        self.abort();
    }

    /// `StrCmp $0 "string" 0 +2`
    pub fn skip_next_entry_unless_0_equals(&mut self, string: &str) {
        let variable = self.string(VARIABLE_0);
        let string = self.string(string);
        // Jump addresses are encoded as the index of the entry + 1
        let address = i32::try_from(self.entries.len()).unwrap() + 3;
        self.entry(26, [variable, string, NONE, address, 0, 0]);
    }

    /// `Abort`
    pub fn abort(&mut self) {
        self.entry(3, [NONE; 6]);
    }

    /// `Quit`
    pub fn quit(&mut self) {
        self.entry(4, [NONE; 6]);
    }

    /// `Call`, with the index of the function's first entry.
    pub fn call(&mut self, function: i32) {
        // Addresses are encoded as the index of the entry + 1
        self.entry(5, [function + 1, 0, 0, 0, 0, 0]);
    }

    /// `Call`, with the section's code as the function.
    pub fn call_section(&mut self) {
        self.call(0);
    }

    /// Ends the section or function and starts a new function, returning the index of its first
    /// entry.
    pub fn start_function(&mut self) -> i32 {
        self.entry(1, [NONE; 6]);
        i32::try_from(self.entries.len()).unwrap()
    }

    /// Starts `Function .onInit`, which is executed before the section, returning the index of its
    /// first entry.
    pub fn start_on_init(&mut self) -> i32 {
        self.code_on_init = self.start_function();
        self.code_on_init
    }

    /// `Goto`, with the index of the entry to jump to.
    pub fn go_to(&mut self, entry: i32) {
        // Jump addresses are encoded as the index of the entry + 1
        self.entry(2, [entry + 1, 0, 0, 0, 0, 0]);
    }

    /// `CallInstDLL "$PLUGINSDIR\dll" function`
    pub fn call_plugin(&mut self, dll: &str, function: &str) {
        let dll = self.string(format!(r"$PLUGINSDIR\{dll}"));
        let function = self.string(function);
        self.entry(44, [dll, function, 0, 0, 0, 0]);
    }

    /// `WriteRegStr HKCU "Software" "name" "value"`
    pub fn write_registry_string(&mut self, name: &str, value: &str) {
        const HKEY_CURRENT_USER: i32 = 0x8000_0001_u32.cast_signed();
        const REG_SZ: i32 = 1;

        let key = self.string("Software");
        let name = self.string(name);
        let value = self.string(value);
        self.entry(51, [HKEY_CURRENT_USER, key, name, value, REG_SZ, REG_SZ]);
    }

    /// `File "name"`
    pub fn extract_file(&mut self, name: impl AsRef<[u8]>, contents: &[u8]) {
        let position = self.add_file(contents);
        self.extract_file_at(name, position);
    }

    /// `File "name"`, for a file that is not compressed even if the installer is.
    pub fn extract_stored_file(&mut self, name: &str, contents: &[u8]) {
        let position = self.add_data(contents, false);
        self.extract_file_at(name, position);
    }

    /// `File "/oname=$0.exe" "file"`
    pub fn extract_exe_named_by_0(&mut self, contents: &[u8]) {
        let position = self.add_file(contents);
        self.extract_file_at([VARIABLE_0, b".exe"].concat(), position);
    }

    /// `${For} $0 1 2`, but with the given names: `File "/oname=$0.exe" "file"`, `${Next}`
    pub fn extract_exe_for_each_name(&mut self, [first, second]: [&str; 2], contents: &[u8]) {
        self.push(second);
        self.push(first);
        // Jump addresses are encoded as the index of the entry + 1
        let start = i32::try_from(self.entries.len()).unwrap() + 1;
        self.pop_to_0();
        self.extract_exe_named_by_0(contents);
        let variable = self.string(VARIABLE_0);
        let second = self.string(second);
        self.entry(26, [variable, second, NONE, start, 0, 0]);
    }

    fn extract_file_at(&mut self, name: impl AsRef<[u8]>, position: i32) {
        // A date of `u64::MAX` represents no date
        let name = self.string(name);
        self.entry(20, [0, name, position, -1, -1, 0]);
    }

    /// `${If} ${RunningX64}`, `File "x64\name"`, `${Else}`, `File "x86\name"`, `${EndIf}`
    pub fn extract_file_if_running_x64(
        &mut self,
        name: impl AsRef<[u8]> + Copy,
        x64: &[u8],
        x86: &[u8],
    ) {
        // The result of the system call isn't simulated, which leaves this on the stack
        self.push("|");
        self.pop_to_0();
        let variable = self.string(VARIABLE_0);
        let zero = self.string("0");
        // Jump addresses are encoded as the index of the entry + 1
        let else_address = i32::try_from(self.entries.len()).unwrap() + 4;
        self.entry(26, [variable, zero, else_address, NONE, 0, 0]);
        let position = self.add_file(x64);
        self.extract_file_at(name, position);
        self.skip_next_entry();
        let position = self.add_file(x86);
        self.extract_file_at(name, position);
    }

    /// `Goto +2`
    pub fn skip_next_entry(&mut self) {
        // Jump addresses are encoded as the index of the entry + 1
        let address = i32::try_from(self.entries.len()).unwrap() + 3;
        self.entry(2, [address, 0, 0, 0, 0, 0]);
    }

    /// `RMDir /r "path"`
    pub fn remove_directory(&mut self, path: &str) {
        let path = self.string(path);
        let flags = DelFlags::DIRECTORY | DelFlags::RECURSE;
        self.entry(23, [path, flags.bits().cast_signed(), 0, 0, 0, 0]);
    }

    /// `WriteUninstaller "name"`
    pub fn write_uninstaller(&mut self, name: &str) {
        // The installer stores the uninstaller's icons, rather than an executable. If this was read
        // as one, it would have an unknown machine type.
        let icons = 0x40_u32.to_le_bytes().repeat(32);
        let position = self.add_file(&icons);
        self.write_uninstaller_at(name, position, i32::try_from(icons.len()).unwrap());
    }

    /// `WriteUninstaller "name"`, for an installer that uses `!uninstfinalize`.
    pub fn write_finalized_uninstaller(&mut self, name: &str) {
        // The installer stores a complete uninstaller, which has the same stub as the installer
        let position = self.add_file(&pe(IMAGE_FILE_MACHINE_I386));
        self.write_uninstaller_at(name, position, 0);
    }

    fn write_uninstaller_at(&mut self, name: &str, position: i32, icon_size: i32) {
        let name = self.string(name);
        self.entry(62, [name, position, icon_size, NONE, 0, 0]);
    }

    /// Adds a file, compressing it separately if the installer is not solid, returning its position.
    fn add_file(&mut self, contents: &[u8]) -> i32 {
        if self.is_solid || self.compression == Compression::None {
            self.add_data(contents, false)
        } else {
            self.add_data(&self.compress(contents), true)
        }
    }

    /// Adds a data block prefixed with its size, returning its position.
    fn add_data(&mut self, data: &[u8], is_compressed: bool) -> i32 {
        let position = self.data.len();
        self.data.extend(data_block(data, is_compressed));
        i32::try_from(position).unwrap()
    }

    fn compress(&self, data: &[u8]) -> Vec<u8> {
        /// `lc = 3`, `lp = 0`, `pb = 2`
        const LZMA_PROPS: u8 = 0x5D;
        const LZMA_DICTIONARY_SIZE: u32 = 1 << 16;

        match self.compression {
            Compression::Lzma(_) => {
                let options = LzmaOptions {
                    dict_size: LZMA_DICTIONARY_SIZE,
                    ..LzmaOptions::default()
                };
                let mut out = vec![LZMA_PROPS];
                out.extend(LZMA_DICTIONARY_SIZE.to_le_bytes());
                let mut writer = LzmaWriter::new_no_header(out, &options, true).unwrap();
                writer.write_all(data).unwrap();
                writer.finish().unwrap()
            }
            Compression::Zlib => {
                let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap()
            }
            Compression::BZip2 => unimplemented!("NSIS uses a modified bzip2 format"),
            Compression::None => data.to_vec(),
        }
    }

    /// Returns the uncompressed header, which contains the script.
    pub fn header(&self) -> Vec<u8> {
        const BLOCKS: usize = 8;
        const HEADER_SIZE: usize = size_of::<u32>() * (1 + BLOCKS * 2 + 58);
        const CODE_ON_INIT: usize = 10;
        const CODE_ON_INST_SUCCESS: usize = 11;

        let section = [NONE; 6];

        let mut entries = self.entries.clone();
        entries.push([1, 0, 0, 0, 0, 0, 0]); // Return

        let mut strings = self.strings.clone();
        strings.resize(strings.len().next_multiple_of(size_of::<u32>()), 0);

        let mut language_table = 1033_u16.to_le_bytes().to_vec();
        for field in [0, 0, NONE, NONE, Self::APP_NAME_OFFSET] {
            language_table.extend(field.to_le_bytes());
        }

        let to_bytes = |ints: &[i32]| ints.iter().copied().flat_map(i32::to_le_bytes).collect();
        let blocks: [(Vec<u8>, usize); BLOCKS] = [
            (Vec::new(), 0),
            (to_bytes(&section), 1),
            (to_bytes(entries.as_flattened()), entries.len()),
            (strings, 0),
            (language_table, 1),
            (Vec::new(), 0),
            (Vec::new(), 0),
            (Vec::new(), 0),
        ];

        let mut header = 0_u32.to_le_bytes().to_vec();
        let mut offset = HEADER_SIZE;
        for (block, count) in &blocks {
            header.extend(u32::try_from(offset).unwrap().to_le_bytes());
            header.extend(u32::try_from(*count).unwrap().to_le_bytes());
            offset += block.len();
        }

        let mut fields = [NONE; 58];
        fields[CODE_ON_INIT] = self.code_on_init;
        fields[CODE_ON_INST_SUCCESS] = -1;
        header.extend(fields.into_iter().flat_map(i32::to_le_bytes));

        assert_eq!(header.len(), HEADER_SIZE);
        header.extend(blocks.into_iter().flat_map(|(block, _)| block));
        header
    }

    /// Returns the installer's executable.
    pub fn build(&self) -> Vec<u8> {
        let header = self.header();
        let header_size = u32::try_from(header.len()).unwrap().to_le_bytes();

        let data = if self.is_solid {
            self.compress(&[&header_size, &*header, &*self.data].concat())
        } else {
            let is_compressed = self.compression != Compression::None;
            let mut data = data_block(&self.compress(&header), is_compressed);
            data.extend(&self.data);
            data
        };

        let mut installer = pe(IMAGE_FILE_MACHINE_I386);
        installer.extend(0_u32.to_le_bytes());
        installer.extend(b"\xEF\xBE\xAD\xDENullsoftInst");
        installer.extend(header_size);
        installer.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
        installer.extend(data);
        installer
    }
}

fn data_block(data: &[u8], is_compressed: bool) -> Vec<u8> {
    let size = u32::try_from(data.len()).unwrap() | (u32::from(is_compressed) << 31);
    [&size.to_le_bytes(), data].concat()
}

/// Returns a 32-bit executable with a single empty section and the given COFF machine type.
pub fn pe(machine: u16) -> Vec<u8> {
    const PE_OFFSET: u32 = 0x40;
    const SECTION_OFFSET: u32 = 0x200;
    const SECTION_SIZE: u32 = 0x200;

    let mut pe = b"MZ".to_vec();
    pe.resize(0x3C, 0);
    pe.extend(PE_OFFSET.to_le_bytes());
    pe.extend(b"PE\0\0");

    let mut coff_header = [0; 20];
    coff_header[..2].copy_from_slice(&machine.to_le_bytes());
    coff_header[2..4].copy_from_slice(&1_u16.to_le_bytes());
    pe.extend(coff_header);

    let mut optional_header = [0; 96];
    optional_header[..2].copy_from_slice(&0x10B_u16.to_le_bytes());
    pe.extend(optional_header);

    let mut section_header = [0; 40];
    section_header[16..20].copy_from_slice(&SECTION_SIZE.to_le_bytes());
    section_header[20..24].copy_from_slice(&SECTION_OFFSET.to_le_bytes());
    pe.extend(section_header);

    pe.resize((SECTION_OFFSET + SECTION_SIZE) as usize, 0);
    pe
}

/// Returns an MSIX bundle that contains the app for each of the given processor architectures.
pub fn msix_bundle(architectures: &[&str]) -> Vec<u8> {
    let packages = architectures
        .iter()
        .map(|architecture| (format!("TestApp_{architecture}.msix"), msix(architecture)))
        .collect::<Vec<_>>();
    let manifest = packages
        .iter()
        .map(|(name, _)| format!(r#"<Package Type="application" FileName="{name}" />"#))
        .collect::<String>();
    let manifest = format!(
        r#"<Bundle><Identity Name="Test" Publisher="CN=Test" Version="1.0.0.0" />{manifest}</Bundle>"#
    );

    let mut files = vec![
        ("AppxMetadata/AppxBundleManifest.xml", manifest.as_bytes()),
        ("AppxSignature.p7x", b""),
    ];
    files.extend(packages.iter().map(|(name, package)| (&**name, &**package)));
    zip(&files)
}

/// Returns an MSIX package with the given processor architecture.
pub fn msix(architecture: &str) -> Vec<u8> {
    msix_with_attribute(&format!(r#"ProcessorArchitecture="{architecture}""#))
}

/// Returns an MSIX package that doesn't specify a processor architecture.
pub fn msix_without_architecture() -> Vec<u8> {
    msix_with_attribute("")
}

/// Returns an MSIX package with an additional attribute in its identity.
fn msix_with_attribute(attribute: &str) -> Vec<u8> {
    let manifest = format!(
        r#"<Package>
            <Identity Name="Test" Publisher="CN=Test" Version="1.0.0.0" {attribute} />
        </Package>"#
    );
    zip(&[
        ("AppxManifest.xml", manifest.as_bytes()),
        ("AppxSignature.p7x", b""),
    ])
}

/// Returns a ZIP archive with the given file names and contents.
fn zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, contents) in files {
        zip.start_file(name, options).unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
