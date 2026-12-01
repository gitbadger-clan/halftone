//! Input asset: bytes plus the little metadata every layer needs.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// Coarse media type. Sources declare which they support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    /// Still image.
    Image,
    /// Video (container with video track).
    Video,
    /// Audio.
    Audio,
    /// Plain text.
    Text,
}

/// An asset loaded into memory. Kept simple on purpose; sources decode what they need.
#[derive(Debug, Clone)]
pub struct Asset {
    /// Original path, if any.
    pub path: Option<PathBuf>,
    /// Raw bytes.
    pub bytes: Vec<u8>,
    /// Detected modality.
    pub modality: Modality,
    /// Sniffed MIME type (from magic bytes, not extension).
    pub mime: String,
    /// SHA-256 of `bytes`, hex.
    pub sha256: String,
}

/// SHA-256 of `bytes` as lowercase hex — the same digest [`Asset`] records, for
/// callers that need to compare content without building an asset.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

impl Asset {
    /// Build from bytes, sniffing modality and MIME from magic bytes.
    pub fn from_bytes(bytes: Vec<u8>, path: Option<PathBuf>) -> crate::Result<Self> {
        let (modality, mime) = sniff(&bytes)
            .ok_or_else(|| crate::Error::Unsupported("unrecognised file type".into()))?;
        let sha256 = hex::encode(Sha256::digest(&bytes));
        Ok(Self {
            path,
            bytes,
            modality,
            mime: mime.to_string(),
            sha256,
        })
    }

    /// Build from a file.
    pub fn from_path(path: impl AsRef<Path>) -> crate::Result<Self> {
        let p = path.as_ref();
        let bytes = std::fs::read(p)?;
        Self::from_bytes(bytes, Some(p.to_path_buf()))
    }

    /// Build a text asset explicitly (text has no magic bytes).
    pub fn text(s: impl Into<String>, path: Option<PathBuf>) -> Self {
        let bytes = s.into().into_bytes();
        let sha256 = hex::encode(Sha256::digest(&bytes));
        Self {
            path,
            bytes,
            modality: Modality::Text,
            mime: "text/plain".into(),
            sha256,
        }
    }

    /// Serializable summary for reports.
    pub fn info(&self) -> AssetInfo {
        AssetInfo {
            path: self.path.clone(),
            modality: self.modality,
            mime: self.mime.clone(),
            sha256: self.sha256.clone(),
            size_bytes: self.bytes.len() as u64,
        }
    }
}

/// Serializable asset summary embedded in every [`crate::Inspection`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetInfo {
    /// Original path.
    pub path: Option<PathBuf>,
    /// Modality.
    pub modality: Modality,
    /// MIME type.
    pub mime: String,
    /// SHA-256 hex.
    pub sha256: String,
    /// Size in bytes.
    pub size_bytes: u64,
}

/// Minimal magic-byte sniffer. Extend as formats are added; never trust extensions.
fn sniff(b: &[u8]) -> Option<(Modality, &'static str)> {
    use Modality::*;
    if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some((Image, "image/jpeg"));
    }
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((Image, "image/png"));
    }
    if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        return Some((Image, "image/webp"));
    }
    if b.len() > 12 && &b[0..4] == b"RIFF" && &b[8..12] == b"WAVE" {
        return Some((Audio, "audio/wav"));
    }
    if b.starts_with(b"fLaC") {
        return Some((Audio, "audio/flac"));
    }
    if b.starts_with(b"ID3") || (b.len() > 1 && b[0] == 0xFF && (b[1] & 0xE0) == 0xE0) {
        return Some((Audio, "audio/mpeg"));
    }
    if b.len() > 12 && &b[4..8] == b"ftyp" {
        // MP4/MOV/HEIF family, told apart by brand.
        return Some(if has_heif_brand(b) {
            (Image, "image/heif")
        } else {
            (Video, "video/mp4")
        });
    }
    if b.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some((Video, "video/webm"));
    }
    None
}

/// Brands that say "a HEIF or AVIF image with an item directory": the same set
/// `halftone_formats::heif::is_heif` goes by.
const HEIF_BRANDS: [&[u8; 4]; 6] = [b"heic", b"heix", b"mif1", b"mif2", b"avif", b"MiHE"];

/// Does the `ftyp` box these bytes start with name a HEIF brand, as its major brand
/// or among its compatible brands? The compatible brands matter: an animated AVIF
/// has the major brand `avis` and lists `avif` and `mif1` after it (measured on a
/// file written by libavif 1.4.2), and going by the major brand alone it was taken
/// for a video, so no image source looked at it.
///
/// A file that names none of them is not an image here. ExifTool's `Mini.avif` is
/// one: major brand `mif3`, no compatible brands, and no item directory either.
fn has_heif_brand(b: &[u8]) -> bool {
    let size = b
        .get(..4)
        .map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize);
    // The box as far as the bytes go; never more than a ftyp could sensibly hold.
    let end = size.clamp(12, 4096).min(b.len());
    let major = b.get(8..12);
    let compatible = b.get(16..end).unwrap_or(&[]).chunks_exact(4);
    major
        .into_iter()
        .chain(compatible)
        .any(|brand| HEIF_BRANDS.iter().any(|h| brand == h.as_slice()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_jpeg_and_png() {
        let jpg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 0];
        assert_eq!(sniff(&jpg), Some((Modality::Image, "image/jpeg")));
        let png = b"\x89PNG\r\n\x1a\n\0\0".to_vec();
        assert_eq!(sniff(&png), Some((Modality::Image, "image/png")));
    }

    /// A `ftyp` box: major brand, minor version, compatible brands.
    fn ftyp(major: &[u8; 4], minor: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let mut v = ((16 + 4 * compatible.len()) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(major);
        v.extend_from_slice(minor);
        for c in compatible {
            v.extend_from_slice(*c);
        }
        v.extend_from_slice(&[0, 0, 0, 8, b'f', b'r', b'e', b'e']);
        v
    }

    #[test]
    fn heif_and_avif_are_images_by_any_of_their_brands() {
        let image = Some((Modality::Image, "image/heif"));
        let video = Some((Modality::Video, "video/mp4"));
        let zero = b"\0\0\0\0";
        // By the major brand, as before.
        for major in [b"heic", b"heix", b"mif1", b"avif", b"mif2", b"MiHE"] {
            assert_eq!(sniff(&ftyp(major, zero, &[])), image);
        }
        // By a compatible brand: what libavif writes for an animated AVIF.
        let animated = ftyp(
            b"avis",
            zero,
            &[b"avif", b"avis", b"msf1", b"iso8", b"mif1"],
        );
        assert_eq!(sniff(&animated), image);
        assert_eq!(sniff(&ftyp(b"heim", zero, &[b"isom", b"heic"])), image);
        // Video stays video.
        assert_eq!(
            sniff(&ftyp(b"isom", zero, &[b"isom", b"iso2", b"mp41"])),
            video
        );
        assert_eq!(sniff(&ftyp(b"qt  ", zero, &[b"qt  "])), video);
        // The minor version is not a brand: `mif3` with `avif` there and no
        // compatible brands (ExifTool's Mini.avif) names none of them.
        assert_eq!(sniff(&ftyp(b"mif3", b"avif", &[])), video);
        // A box that claims more than the bytes hold, or less than a ftyp needs, is
        // read as far as it goes and never past the end.
        let mut long = ftyp(b"isom", zero, &[b"mp41"]);
        long[..4].copy_from_slice(&0x0100_0000u32.to_be_bytes());
        assert_eq!(sniff(&long), video);
        let mut short = ftyp(b"isom", zero, &[b"avif"]);
        short[..4].copy_from_slice(&8u32.to_be_bytes());
        assert_eq!(sniff(&short), video);
        // Brands beyond the box are another box's bytes.
        let mut next = ftyp(b"isom", zero, &[b"mp41"]);
        next.extend_from_slice(b"avif");
        assert_eq!(sniff(&next), video);
    }

    #[test]
    fn unknown_is_none() {
        assert_eq!(sniff(b"hello"), None);
    }

    #[test]
    fn asset_hashes_bytes() {
        let a = Asset::from_bytes(vec![0xFF, 0xD8, 0xFF, 0xE0], None).unwrap();
        assert_eq!(a.sha256.len(), 64);
        assert_eq!(a.modality, Modality::Image);
    }
}
