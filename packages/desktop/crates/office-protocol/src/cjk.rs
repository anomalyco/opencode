//! Shared pinned metadata for the optional Chinese, Japanese, and Korean Noto font pack
//! (27 MB), downloaded on first need rather than bundled.

/// The pack's version, the folder it installs into under the fonts directory.
pub const VERSION: &str = "0.4.2";

/// Upstream BetterOffice raw assets base URL at the pinned commit.
pub const BASE_URL: &str = "https://raw.githubusercontent.com/openooxml/betteroffice/ed0a3cea5bd24119c4f2e144a978849177e06fcd/packages/fonts-cjk/assets";

/// Every file of the pack, its exact byte size, and its SHA-256 hex digest (manifest last so a
/// complete folder is the only one that reads as installed).
pub const FILES: &[(&str, u64, &str)] = &[
    ("NotoSansSC-Regular.otf.zst", 6_444_964, "77d3e2ce92f605b1f2bce135f069ab841a2e534718ddf02f0831f3f2c685be73"),
    ("NotoSansTC-Regular.otf.zst", 4_456_580, "ca029b7401b9f2c377d1f085f79ec5f3364cfc56e26691cc874f10bb5eb17bb6"),
    ("NotoSansJP-Regular.otf.zst", 3_595_531, "d57a65d832e8d4a2b3e77109e99ce29c5f6a51c00b201c848bf5c30c9a999253"),
    ("NotoSansKR-Regular.otf.zst", 3_420_953, "d402cd7d2b59d8059308c6b62ebbfcc88205f629c6ee471f05a33d9ef316bffb"),
    ("NotoSerifSC-Regular.otf.zst", 8_743_526, "423fcbae39396201b9f1df57e77bc10756ce7764750327ec05f2e47bd02b9d8b"),
    ("manifest.json", 2_619, "d22ab29f48d7a46bc77b90f4cacfc942b1a13e49124f0f75cfdd0dc74a7e3eba"),
];
