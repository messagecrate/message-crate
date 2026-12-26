//! The wtsexporter release the desktop app downloads, and the SHA-256 of
//! each platform's file. Only that file counts as wtsexporter in the Tools
//! Directory (#2692): the app needs the fork's build whose `key_id` and
//! `reply` are whole ids on an iPhone and whose media messages carry
//! `file_size`, so another build is not a working copy, and a copy still
//! being written is not the file yet.
//!
//! The desktop app's download (`src-tauri/src/tool_downloads/pins.rs`)
//! reads its wtsexporter pin from here, so the file the lookup accepts and
//! the file the download fetches are one. A newer release is a change to
//! this file, to the user guide's troubleshooting page,
//! `docs/src/content/docs/docs/user/features/admin/troubleshooting.md`, and
//! to the developer install in `AGENTS.md` and
//! `docs/src/content/docs/docs/developer/contributing.md`, which name it.

/// The project the wtsexporter files come from: Message Crate's fork, whose
/// JSON says who sent each message and who is in each group.
pub const WTSEXPORTER_REPO: &str = "messagecrate/WhatsApp-Chat-Exporter";

/// The fork release pinned, on the original's 0.14.0: `key_id` and `reply`
/// are whole ids on an iPhone, and a media message has `file_size`, the
/// size WhatsApp recorded for its file.
pub const WTSEXPORTER_RELEASE: &str = "0.14.0-mc.3";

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
/// `SHA256SUMS` asset, read on 2026-12-26; the app never fetches that file.
/// The release has a file for Linux on ARM, which the app does not download
/// yet.
const WTSEXPORTER_FILES: &[(&str, &str, WtsexporterFile)] = &[
    (
        "linux",
        "x86_64",
        WtsexporterFile {
            asset: "wtsexporter_linux_x64",
            sha256: "4e5e2d100a2a1ebd375a0248796f40132a3442e8aa2632fb0b9ecfa532046250",
        },
    ),
    (
        "macos",
        "x86_64",
        WtsexporterFile {
            asset: "wtsexporter_macos_x64",
            sha256: "e2cfdd77f212d8915ea1a01287b0b7e27e4218eb550aef2882f53d50de28ced5",
        },
    ),
    (
        "macos",
        "aarch64",
        WtsexporterFile {
            asset: "wtsexporter_macos_arm64",
            sha256: "df665c12b41de2bf50d0fe7acc7c82e59204319c2e02b4d14a4f2cdea0910c13",
        },
    ),
    (
        "windows",
        "x86_64",
        WtsexporterFile {
            asset: "wtsexporter_win_x64.exe",
            sha256: "0b0a5577b0eac0e958590477817de0f04aeb7535007440413faec599f6ae4df6",
        },
    ),
    (
        "windows",
        "aarch64",
        WtsexporterFile {
            asset: "wtsexporter_win_arm64.exe",
            sha256: "8d6231a5392ced14e1400543ebae560bffe74ed0c6ce26b20642d469298fb9ff",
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
