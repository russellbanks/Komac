use std::fs::File;

use winget_types::{Sha256String, installer::ReleaseDate};

use crate::download::Download;

pub struct DownloadedFile {
    pub file: File,
    pub download: Download,
    pub sha256: Sha256String,
    pub last_modified: Option<ReleaseDate>,
}
