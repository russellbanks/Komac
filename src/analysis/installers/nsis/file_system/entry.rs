use std::fmt;

use compact_str::CompactString;
use jiff::Timestamp;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FsEntry {
    File {
        name: CompactString,
        modified_at: Option<Timestamp>,
        position: Option<u64>,
    },
    Link {
        name: CompactString,
        target: CompactString,
    },
    Directory(CompactString),
}

impl FsEntry {
    /// Creates a new root [`FsEntry`].
    ///
    /// This will be a [directory] with a path of `/`.
    ///
    /// [Directory]: Self::Directory
    #[inline]
    pub const fn new_root() -> Self {
        Self::Directory(CompactString::const_new("/"))
    }

    /// Creates a new file [`FsEntry`] from a name, an optional modified at [timestamp], and the
    /// position of its data in the installer if it was extracted from it.
    ///
    /// [timestamp]: Timestamp
    pub fn new_file<T, D, P>(name: T, modified_at: D, position: P) -> Self
    where
        T: Into<CompactString>,
        D: Into<Option<Timestamp>>,
        P: Into<Option<u64>>,
    {
        Self::File {
            name: name.into(),
            modified_at: modified_at.into(),
            position: position.into(),
        }
    }

    /// Creates a new link [`FsEntry`] from a name and target.
    pub fn new_link<T, U>(name: T, target: U) -> Self
    where
        T: Into<CompactString>,
        U: Into<CompactString>,
    {
        Self::Link {
            name: name.into(),
            target: target.into(),
        }
    }

    /// Creates a new directory [`FsEntry`] from a name.
    pub fn new_directory<T>(name: T) -> Self
    where
        T: Into<CompactString>,
    {
        Self::Directory(name.into())
    }

    /// Returns the entry's name as a string slice.
    pub fn name(&self) -> &str {
        match self {
            Self::File { name, .. } | Self::Link { name, .. } | Self::Directory(name) => {
                name.as_str()
            }
        }
    }

    /// Returns the modified at [timestamp] if this entry is a file, or None if it is a directory.
    ///
    /// [timestamp]: Timestamp
    pub const fn modified_at(&self) -> Option<&Timestamp> {
        match self {
            Self::File { modified_at, .. } => modified_at.as_ref(),
            Self::Link { .. } | Self::Directory(_) => None,
        }
    }

    /// Returns the position of the file's data in the installer, or None if this entry was not
    /// extracted from it.
    pub const fn position(&self) -> Option<u64> {
        match self {
            Self::File { position, .. } => *position,
            Self::Link { .. } | Self::Directory(_) => None,
        }
    }

    /// Returns `true` if this entry is a file.
    #[must_use]
    #[inline]
    pub const fn is_file(&self) -> bool {
        matches!(self, Self::File { .. })
    }

    /// Returns `true` if this entry is a link.
    #[must_use]
    #[inline]
    pub const fn is_link(&self) -> bool {
        matches!(self, Self::Link { .. })
    }

    /// Returns `true` if this entry is a directory.
    #[must_use]
    #[inline]
    pub const fn is_directory(&self) -> bool {
        matches!(self, Self::Directory { .. })
    }
}

impl fmt::Debug for FsEntry {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::File {
                name,
                modified_at,
                position,
            } => {
                if let Some(modified_at) = modified_at {
                    f.debug_struct("File")
                        .field("Name", name)
                        .field("ModifiedAt", modified_at)
                        .field("Position", position)
                        .finish()
                } else {
                    f.debug_tuple("File").field(name).finish()
                }
            }
            Self::Link { name, target } => f
                .debug_struct("Link")
                .field("Name", name)
                .field("Target", target)
                .finish(),
            Self::Directory(name) => f.debug_tuple("Directory").field(name).finish(),
        }
    }
}

impl fmt::Display for FsEntry {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.name().fmt(f)
    }
}
