//! The wtsexporter release the desktop app downloads, and the SHA-256 of
//! each platform's file. Only that file counts as wtsexporter in the Tools
//! Directory (#2692): the app needs the fork's first build whose `key_id`
//! and `reply` are whole ids on an iPhone, so another build is not a working
//! copy, and a copy still being written is not the file yet.
//!
//! The desktop app's download (`src-tauri/src/tool_downloads/pins.rs`)
//! reads its wtsexporter pin from here, so the file the lookup accepts and
//! the file the download fetches are one. A newer release is a change to
//! this file, to [`super::RELEASE_FILE_HINT`], to the user guide's
//! troubleshooting page,
//! `docs/src/content/docs/docs/user/features/admin/troubleshooting.md`, and
//! to the developer install in `AGENTS.md` and
//! `docs/src/content/docs/docs/developer/contributing.md`, which name it.

/// The project the wtsexporter files come from: Message Crate's fork, whose
/// JSON says who sent each message and who is in each group.
pub const WTSEXPORTER_REPO: &str = "messagecrate/WhatsApp-Chat-Exporter";

/// The fork release pinned, the first on the original's 0.14.0, whose
/// `key_id` and `reply` are whole ids on an iPhone.
pub const WTSEXPORTER_RELEASE: &str = "0.14.0-mc.1";

/// One platform's wtsexporter file in the pinned release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WtsexporterFile {
    /// The release asset's name.
    pub asset: &'static str,
    /// The asset's SHA-256, which is the program's: the file is not packed.
    pub sha256: &'static str,
}

/// The wtsexporter file for each platform the fork builds for, as
/// `(os, arch, file)`. The checksums are copied from the release's
/// `SHA256SUMS` asset, read on 2026-12-25; the app never fetches that file.
/// The release has a file for Linux on ARM, which the app does not download
/// yet.
const WTSEXPORTER_FILES: &[(&str, &str, WtsexporterFile)] = &[
    (
        "linux",
        "x86_64",
        WtsexporterFile {
            asset: "wtsexporter_linux_x64",
            sha256: "e482e327256c29cb6edd3104e1343a18088a80701408196b060cd76d19d77490",
        },
    ),
    (
        "macos",
        "x86_64",
        WtsexporterFile {
            asset: "wtsexporter_macos_x64",
            sha256: "4ef5426d72a560791e383919444f9cdc3047221ced5071a6ee9017624f988e0b",
        },
    ),
    (
        "macos",
        "aarch64",
        WtsexporterFile {
            asset: "wtsexporter_macos_arm64",
            sha256: "952deaadd8b1bdfbff9c307d2efde186b27062dcd8faa1639310af55c2f735cf",
        },
    ),
    (
        "windows",
        "x86_64",
        WtsexporterFile {
            asset: "wtsexporter_win_x64.exe",
            sha256: "d1cef160acf70f2e7bbe604ca81b4a8626365ff32c86e94fae3a88fc5446d9e8",
        },
    ),
    (
        "windows",
        "aarch64",
        WtsexporterFile {
            asset: "wtsexporter_win_arm64.exe",
            sha256: "134d422bfccbfb0391dadb7cbbace4b437b4126fe102ec2258102582744d601d",
        },
    ),
];

/// The pinned wtsexporter file for a computer whose `std::env::consts` are
/// `os` and `arch`. `None` where the app has no download, as on Linux on
/// ARM.
pub fn pinned_wtsexporter(os: &str, arch: &str) -> Option<WtsexporterFile> {
    WTSEXPORTER_FILES
        .iter()
        .find(|(file_os, file_arch, _)| *file_os == os && *file_arch == arch)
        .map(|&(_, _, file)| file)
}

/// The pinned file's SHA-256 for this computer, `None` where there is none.
pub(super) fn pinned_sha256_here() -> Option<&'static str> {
    pinned_wtsexporter(std::env::consts::OS, std::env::consts::ARCH).map(|file| file.sha256)
}
