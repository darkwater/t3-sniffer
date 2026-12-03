//! A 128×64 monochrome framebuffer that prints itself to the terminal as an image, using the
//! kitty graphics protocol (kitty, ghostty, wezterm, konsole). Pixels are scaled up by [`SCALE`].

use std::{fmt, string::String, vec, vec::Vec};

use embedded_graphics::{pixelcolor::BinaryColor, prelude::*};

use crate::{HEIGHT, WIDTH};

pub const SCALE: u32 = 4;

/// Lit and unlit pixel colors (RGB).
const ON: [u8; 3] = [0xff, 0xff, 0xff];
const OFF: [u8; 3] = [0x10, 0x10, 0x10];

pub struct TermDisplay {
    pixels: Vec<bool>,
}

impl TermDisplay {
    pub fn new() -> Self {
        Self {
            pixels: vec![false; (WIDTH * HEIGHT) as usize],
        }
    }

    /// The scaled-up image as packed RGB.
    fn rgb(&self) -> Vec<u8> {
        let mut rgb = Vec::with_capacity((WIDTH * HEIGHT * SCALE * SCALE * 3) as usize);
        for y in 0..HEIGHT * SCALE {
            for x in 0..WIDTH * SCALE {
                let on = self.pixels[((y / SCALE) * WIDTH + x / SCALE) as usize];
                rgb.extend_from_slice(if on { &ON } else { &OFF });
            }
        }
        rgb
    }
}

impl Default for TermDisplay {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginDimensions for TermDisplay {
    fn size(&self) -> Size {
        Size::new(WIDTH, HEIGHT)
    }
}

impl DrawTarget for TermDisplay {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(Point { x, y }, color) in pixels {
            if (0..WIDTH as i32).contains(&x) && (0..HEIGHT as i32).contains(&y) {
                self.pixels[(y as u32 * WIDTH + x as u32) as usize] = color.is_on();
            }
        }
        Ok(())
    }
}

/// Writes the kitty graphics escape sequence that shows the image at the cursor.
impl fmt::Display for TermDisplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let data = base64(&self.rgb());
        // Payloads go in chunks of at most 4096 bytes; `m=1` means more chunks follow.
        let mut chunks = data.as_bytes().chunks(4096).peekable();
        let mut first = true;
        while let Some(chunk) = chunks.next() {
            f.write_str("\x1b_G")?;
            if first {
                write!(f, "a=T,f=24,s={},v={},", WIDTH * SCALE, HEIGHT * SCALE)?;
                first = false;
            }
            let more = chunks.peek().is_some() as u8;
            write!(f, "m={more};{}\x1b\\", core::str::from_utf8(chunk).unwrap())?;
        }
        Ok(())
    }
}

impl TermDisplay {
    /// The scaled-up image as a PNG (uncompressed deflate; no dependencies).
    pub fn png(&self) -> Vec<u8> {
        let (w, h) = (WIDTH * SCALE, HEIGHT * SCALE);
        let rgb = self.rgb();
        let mut raw = Vec::with_capacity(((w * 3 + 1) * h) as usize);
        for row in rgb.chunks((w * 3) as usize) {
            raw.push(0); // filter: none
            raw.extend_from_slice(row);
        }
        // zlib: header, stored blocks of at most 65535 bytes, Adler-32.
        let mut z = vec![0x78, 0x01];
        let mut blocks = raw.chunks(65535).peekable();
        while let Some(block) = blocks.next() {
            z.push(blocks.peek().is_none() as u8);
            let len = block.len() as u16;
            z.extend_from_slice(&len.to_le_bytes());
            z.extend_from_slice(&(!len).to_le_bytes());
            z.extend_from_slice(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &byte in &raw {
            a = (a + byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        z.extend_from_slice(&((b << 16) | a).to_be_bytes());

        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [(b"IHDR", &ihdr), (b"IDAT", &z), (b"IEND", &Vec::new())] {
            png.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let start = png.len();
            png.extend_from_slice(kind);
            png.extend_from_slice(data);
            let crc = crc32(&png[start..]);
            png.extend_from_slice(&crc.to_be_bytes());
        }
        png
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 0x3f) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn base64() {
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"a"), "YQ==");
        assert_eq!(super::base64(b"ab"), "YWI=");
        assert_eq!(super::base64(b"abc"), "YWJj");
        assert_eq!(super::base64(b"hello"), "aGVsbG8=");
    }
}
