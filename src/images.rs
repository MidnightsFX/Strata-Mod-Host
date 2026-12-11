//! Recognising the raster images the server takes as modpack icons from their headers, without decoding them.

use crate::package::png_size;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Image {
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// A PNG, JPEG or WebP image's type and size. SVG is never one: it can carry scripts.
pub fn sniff(b: &[u8]) -> Option<Image> {
    let (mime, (width, height)) = if let Some(size) = png_size(b) {
        ("image/png", size)
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        ("image/jpeg", jpeg_size(b)?)
    } else if b.len() >= 30 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        ("image/webp", webp_size(b)?)
    } else {
        return None;
    };
    (width > 0 && height > 0).then_some(Image { mime, width, height })
}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}

fn le(b: &[u8], at: usize, len: usize) -> Option<u32> {
    Some(b.get(at..at + len)?.iter().rev().fold(0, |n, &x| (n << 8) | u32::from(x)))
}

/// From the first start-of-frame segment. Markers without a length (restart markers, TEM) carry no data.
fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2;
    loop {
        while *b.get(at)? != 0xFF {
            at += 1;
        }
        while *b.get(at)? == 0xFF {
            at += 1;
        }
        let marker = *b.get(at)?;
        at += 1;
        match marker {
            0xD0..=0xD9 | 0x01 => continue,
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => return Some((be16(b, at + 5)?, be16(b, at + 3)?)),
            _ => at += be16(b, at)? as usize,
        }
    }
}

/// From the first chunk: lossy (`VP8 `), lossless (`VP8L`) or extended (`VP8X`, whose canvas holds the others).
fn webp_size(b: &[u8]) -> Option<(u32, u32)> {
    match &b[12..16] {
        b"VP8 " if b[23..26] == [0x9D, 0x01, 0x2A] => Some((le(b, 26, 2)? & 0x3FFF, le(b, 28, 2)? & 0x3FFF)),
        b"VP8L" if b[20] == 0x2F => {
            let bits = le(b, 21, 4)?;
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => Some((le(b, 24, 3)? + 1, le(b, 27, 3)? + 1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::png;

    /// The first bytes of what Pillow writes for a 300x200 image.
    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn reads_the_size_of_each_kind() {
        let size = |b: &[u8]| sniff(b).map(|i| (i.mime, i.width, i.height));
        assert_eq!(size(&png(256, 128)), Some(("image/png", 256, 128)));

        let mut jpeg = hex("ffd8ffe000104a46494600010100000100010000");
        jpeg.extend(hex("ffdb0004aabb")); // a table, skipped by its length
        jpeg.extend(hex("ff")); // fill bytes before a marker
        jpeg.extend(hex("ffc2001108"));
        jpeg.extend(200u16.to_be_bytes());
        jpeg.extend(300u16.to_be_bytes());
        assert_eq!(size(&jpeg), Some(("image/jpeg", 300, 200)));
        assert_eq!(size(&jpeg[..jpeg.len() - 3]), None, "cut short");

        let lossy = hex("52494646bc0000005745425056503820b0000000f010009d012a2c01c8003e6d");
        assert_eq!(size(&lossy), Some(("image/webp", 300, 200)));
        let lossless = hex("5249464624000000574542505650384c180000002f2bc131000750a82217a5ff");
        assert_eq!(size(&lossless), Some(("image/webp", 300, 200)));
        let extended = hex("52494646e800000057454250565038580a000000100000002b0100c7000041");
        assert_eq!(size(&extended), Some(("image/webp", 300, 200)));
    }

    #[test]
    fn other_files_are_not_images() {
        for b in [
            &b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>"[..],
            b"GIF89a\x10\x00\x10\x00",
            b"[General]\nEnabled = true\n",
            b"\xFF\xD8\xFF",
            b"RIFF\x00\x00\x00\x00WEBPVP8 ",
            &png(0, 16),
        ] {
            assert_eq!(sniff(b), None, "{}", String::from_utf8_lossy(b));
        }
    }
}
