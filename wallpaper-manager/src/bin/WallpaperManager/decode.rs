//! Turns image files into pixels, with the decoders that Windows has.

use std::ptr;

use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::Result;

use wallpaper_manager::picture;

/// Only for the thread that has created it, on which COM must be initialised.
pub struct Decoder(IWICImagingFactory);

/// Width and height.
pub type Size = (i32, i32);

pub struct Picture {
    pub size: Size,
    /// Blue, green, red and opacity of every pixel, from top to bottom.
    pub pixels: Vec<u8>,
    /// How large the image itself is, the way it is shown.
    pub full: Size,
}

impl Decoder {
    pub fn new() -> Result<Self> {
        // SAFETY: promised by the callers.
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.map(Decoder)
    }

    /// Decodes an image and makes it as large as `scale` says when it hears how large it is.
    /// Photos are turned the way the camera was held, as Windows does it.
    pub fn decode(&self, content: &[u8], scale: impl FnOnce(Size) -> f64) -> Result<Picture> {
        let quarters = picture::quarters(content);
        let turned = |(width, height): Size| if quarters % 2 == 1 { (height, width) } else { (width, height) };
        // SAFETY: `content` outlives the stream, and `pixels` has the size that CopyPixels is told.
        let (pixels, saved, full) = unsafe {
            let factory = &self.0;
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(content)?;
            let decoder = factory.CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnDemand)?;
            let frame = decoder.GetFrame(0)?;
            let (mut width, mut height) = (0, 0);
            frame.GetSize(&mut width, &mut height)?;
            let full = (width as i32, height as i32);
            let scale = scale(turned(full));
            let scaled = |length: i32| ((f64::from(length) * scale).round() as i32).max(1);
            let saved = (scaled(full.0), scaled(full.1));

            let scaler = factory.CreateBitmapScaler()?;
            scaler.Initialize(&frame, saved.0 as u32, saved.1 as u32, WICBitmapInterpolationModeFant)?;
            let converter = factory.CreateFormatConverter()?;
            let (format, dither, palette) =
                (&GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom);
            converter.Initialize(&scaler, format, dither, None, 0.0, palette)?;
            let mut pixels = vec![0; saved.0 as usize * saved.1 as usize * 4];
            converter.CopyPixels(ptr::null(), saved.0 as u32 * 4, &mut pixels)?;
            (pixels, saved, turned(full))
        };
        Ok(Picture { size: turned(saved), pixels: turn(pixels, saved, quarters), full })
    }
}

/// Turns a picture clockwise by so many quarters.
fn turn(pixels: Vec<u8>, (width, height): Size, quarters: u32) -> Vec<u8> {
    if quarters.is_multiple_of(4) {
        return pixels;
    }
    let new_width = if quarters % 2 == 1 { height } else { width };
    let mut turned = vec![0; pixels.len()];
    for (index, pixel) in (0..).zip(turned.as_chunks_mut::<4>().0) {
        let (x, y) = (index % new_width, index / new_width);
        let (column, row) = match quarters {
            1 => (y, height - 1 - x),
            2 => (width - 1 - x, height - 1 - y),
            _ => (width - 1 - y, x),
        };
        let start = (row as usize * width as usize + column as usize) * 4;
        pixel.copy_from_slice(&pixels[start..start + 4]);
    }
    turned
}

impl Picture {
    /// The middle of the picture on a ground of that size, which can be seen where the picture is
    /// smaller.
    pub fn centered(&self, (width, height): Size, ground: [u8; 4]) -> Vec<u8> {
        let mut pixels = ground.repeat(width as usize * height as usize);
        let (left, top) = ((width - self.size.0) / 2, (height - self.size.1) / 2);
        let columns = left.max(0)..(left + self.size.0).min(width);
        for y in top.max(0)..(top + self.size.1).min(height) {
            let from = ((y - top) as usize * self.size.0 as usize + (columns.start - left) as usize) * 4;
            let to = (y as usize * width as usize + columns.start as usize) * 4;
            let length = columns.len() * 4;
            pixels[to..to + length].copy_from_slice(&self.pixels[from..from + length]);
        }
        pixels
    }
}

#[cfg(test)]
pub mod tests {
    use wallpaper_manager::win::Com;

    use super::*;

    /// The smallest image there is: one red pixel.
    pub fn red() -> Vec<u8> {
        bitmap(&["r"])
    }

    /// A bitmap of 24 bits per pixel from rows of colors, in which every letter is a pixel.
    pub fn bitmap(rows: &[&str]) -> Vec<u8> {
        let (width, height) = (rows[0].len(), rows.len());
        let mut bitmap = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
        bitmap.extend((width as i32).to_le_bytes());
        bitmap.extend((-(height as i32)).to_le_bytes());
        bitmap.extend([1, 0, 24, 0]);
        bitmap.resize(54, 0);
        for row in rows {
            let colors = row.bytes().map(|color| match color {
                b'r' => [0, 0, 0xFF],
                b'g' => [0, 0xFF, 0],
                b'b' => [0xFF, 0, 0],
                _ => unreachable!(),
            });
            bitmap.extend(colors.flatten());
            bitmap.resize(54 + (bitmap.len() - 54).next_multiple_of(4), 0);
        }
        bitmap
    }

    /// The rows of a picture in the same way. Gray is a dot.
    pub fn letters(pixels: &[u8], width: i32) -> Vec<String> {
        let to_letter = |pixel: &[u8]| match pixel {
            // Photos are never exact.
            [..9, ..9, 0xF7..=0xFF, 0xFF] => 'r',
            [..9, 0xF7..=0xFF, ..9, 0xFF] => 'g',
            [0xF7..=0xFF, ..9, ..9, 0xFF] => 'b',
            [0xF0, 0xF0, 0xF0, 0xFF] => '.',
            _ => '?',
        };
        pixels.chunks(width as usize * 4).map(|row| row.chunks(4).map(to_letter).collect()).collect()
    }

    fn decode(content: &[u8], scale: f64) -> Picture {
        let _com = Com::new();
        Decoder::new().unwrap().decode(content, |_| scale).unwrap()
    }

    #[test]
    fn images_are_scaled_and_know_their_full_size() {
        let picture = decode(&bitmap(&["rrgg", "rrgg", "bbbb", "bbbb"]), 0.5);
        assert_eq!((picture.size, picture.full), ((2, 2), (4, 4)));
        assert_eq!(letters(&picture.pixels, 2), ["rg", "bb"]);
        assert_eq!(decode(&red(), 0.001).size, (1, 1), "never nothing");
        assert_eq!(letters(&decode(&red(), 3.0).pixels, 3), ["rrr"; 3]);
    }

    #[test]
    fn photos_are_turned_the_way_the_camera_was_held() {
        // Saved as a wide picture, red on the left and blue on the right.
        let mut photo = include_bytes!("../../../tests/photo.jpg").to_vec();
        let held = photo.windows(8).position(|bytes| bytes == [0, 3, 0, 0, 0, 1, 0, 6]).unwrap() + 7;
        for (number, size, first, last) in
            [(6, (2, 4), "rr", "bb"), (8, (2, 4), "bb", "rr"), (3, (4, 2), "bbrr", "bbrr"), (1, (4, 2), "rrbb", "rrbb")]
        {
            photo[held] = number;
            let _com = Com::new();
            let to_size = |(width, _): Size| f64::from(size.0) / f64::from(width);
            let picture = Decoder::new().unwrap().decode(&photo, to_size).unwrap();
            let rows = letters(&picture.pixels, size.0);
            assert_eq!((picture.size, rows[0].as_str(), rows[size.1 as usize - 1].as_str()), (size, first, last));
            assert_eq!(picture.full.0 > picture.full.1, size.0 > size.1, "{number}: {:?}", picture.full);
        }
    }

    #[test]
    fn pixels_are_turned_one_by_one() {
        let pixels: Vec<u8> = (0..6).flat_map(|n| [n, n, n, n]).collect();
        let turned = |quarters| turn(pixels.clone(), (3, 2), quarters).chunks(4).map(|p| p[0]).collect::<Vec<_>>();
        assert_eq!(turned(0), [0, 1, 2, 3, 4, 5]);
        assert_eq!(turned(1), [3, 0, 4, 1, 5, 2]);
        assert_eq!(turned(2), [5, 4, 3, 2, 1, 0]);
        assert_eq!(turned(3), [2, 5, 1, 4, 0, 3]);
    }

    #[test]
    fn a_picture_is_put_in_the_middle_or_cut_off_evenly() {
        let picture = decode(&bitmap(&["rgb", "rgb"]), 1.0);
        let gray = [0xF0, 0xF0, 0xF0, 0xFF];
        assert_eq!(letters(&picture.centered((5, 4), gray), 5), [".....", ".rgb.", ".rgb.", "....."]);
        assert_eq!(letters(&picture.centered((1, 1), gray), 1), ["g"]);
        assert_eq!(letters(&picture.centered((5, 1), gray), 5), [".rgb."]);
    }
}
