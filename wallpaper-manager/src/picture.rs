//! How large images are, read from the first bytes of their files without decoding them.

use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// In pixels, the way the image is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    /// None if the file isn't an image or is damaged.
    pub fn of(file: &Path) -> io::Result<Option<Size>> {
        Ok(read(&mut BufReader::new(File::open(file)?)).map(|(size, _)| size))
    }
}

/// How a photo has to be turned to be upright, in quarters to the right, according to the camera.
pub fn quarters(content: &[u8]) -> u32 {
    match read(&mut Cursor::new(content)) {
        Some((_, 3 | 4)) => 2,
        Some((_, 5 | 6)) => 1,
        Some((_, 7 | 8)) => 3,
        _ => 0,
    }
}

/// Remembers the sizes of images, so that not every file has to be opened every time.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sizes {
    known: BTreeMap<String, Known>,
    /// Whether there is anything to save.
    #[serde(skip)]
    pub news: bool,
}

#[derive(Debug, Serialize, Deserialize)]
struct Known {
    bytes: u64,
    modified: u64,
    size: Option<Size>,
}

impl Sizes {
    /// The size of an image. Its file is opened only if it is new or isn't what it was before,
    /// judging by its length and the time of the last change.
    pub fn of(&mut self, name: &str, file: &Path, bytes: u64, modified: u64) -> Option<Size> {
        if let Some(known) = self.known.get(name).filter(|known| (known.bytes, known.modified) == (bytes, modified)) {
            return known.size;
        }
        // If another program has the file at the moment, there will be another opportunity.
        let size = Size::of(file).ok()?;
        self.known.insert(name.into(), Known { bytes, modified, size });
        self.news = true;
        size
    }

    /// Forgets all other images.
    pub fn keep_only(&mut self, names: &HashSet<&str>) {
        self.known.retain(|name, _| names.contains(name.as_str()));
    }
}

/// Returns the size and how the camera was held, as a number from 1 to 8.
fn read(file: &mut (impl Read + Seek)) -> Option<(Size, u32)> {
    let mut start = [0; 32];
    file.read_exact(&mut start).ok()?;
    let big = |at: usize| u32::from_be_bytes([start[at], start[at + 1], start[at + 2], start[at + 3]]);
    let little =
        |at: usize, bytes: usize| start[at..at + bytes].iter().rev().fold(0, |n, byte| n << 8 | u32::from(*byte));
    let mut held = None;
    let (width, height) = match (&start[..4], &start[12..16]) {
        (b"\x89PNG", b"IHDR") => (big(16), big(20)),
        ([b'B', b'M', ..], _) if little(14, 4) == 12 => (little(18, 2), little(20, 2)),
        // A negative height means that the rows begin at the top.
        ([b'B', b'M', ..], _) => (little(18, 4), little(22, 4).cast_signed().unsigned_abs()),
        (b"RIFF", b"VP8X") => (little(24, 3) + 1, little(27, 3) + 1),
        (b"RIFF", b"VP8L") => ((little(21, 4) & 0x3FFF) + 1, (little(21, 4) >> 14 & 0x3FFF) + 1),
        (b"RIFF", b"VP8 ") => (little(26, 2) & 0x3FFF, little(28, 2) & 0x3FFF),
        ([0xFF, 0xD8, ..], _) => {
            file.seek(SeekFrom::Start(2)).ok()?;
            read_jpeg(file, &mut held)?
        }
        _ => return None,
    };
    let held = held.unwrap_or(1);
    let size = if held < 5 { Size { width, height } } else { Size { width: height, height: width } };
    (width > 0 && height > 0).then_some((size, held))
}

/// A JPEG is a series of segments. One of them begins the picture and has its size. Before it,
/// there may be one in which a camera has noted how it was held.
fn read_jpeg(file: &mut (impl Read + Seek), held: &mut Option<u32>) -> Option<(u32, u32)> {
    loop {
        while next(file)? != 0xFF {}
        let mut kind = next(file)?;
        while kind == 0xFF {
            kind = next(file)?;
        }
        let length = next_pair(file)?.checked_sub(2)?;
        match kind {
            // These only look like the beginning of a picture, or the picture itself has begun.
            0xC4 | 0xC8 | 0xCC => {}
            0xD8..=0xDA => return None,
            0xC0..=0xCF => {
                next(file)?;
                let (height, width) = (next_pair(file)?.into(), next_pair(file)?.into());
                return Some((width, height));
            }
            0xE1 => {
                let mut content = vec![0; length.into()];
                file.read_exact(&mut content).ok()?;
                // If there are several notes, the first one counts.
                *held = held.or_else(|| how_held(&content));
                continue;
            }
            _ => {}
        }
        file.seek_relative(length.into()).ok()?;
    }
}

fn next(file: &mut impl Read) -> Option<u8> {
    let mut byte = [0];
    file.read_exact(&mut byte).ok().map(|()| byte[0])
}

fn next_pair(file: &mut impl Read) -> Option<u16> {
    Some(u16::from_be_bytes([next(file)?, next(file)?]))
}

/// What a camera wrote about that in the Exif format. The numbers from 5 mean that it was turned by
/// a quarter.
fn how_held(content: &[u8]) -> Option<u32> {
    let content = content.strip_prefix(b"Exif\0\0")?;
    let big_endian = content.starts_with(b"MM");
    let number = |at: usize, bytes: usize| {
        let digits = content.get(at..at.checked_add(bytes)?)?.iter().map(|byte| u32::from(*byte));
        let join = |number: u32, digit| number << 8 | digit;
        Some(if big_endian { digits.fold(0, join) } else { digits.rev().fold(0, join) })
    };
    let table = number(4, 4)? as usize;
    let entries = number(table, 2)? as usize;
    let entry = (0..entries).map(|n| table + 2 + n * 12).find(|entry| number(*entry, 2) == Some(0x0112))?;
    number(entry + 8, 2).filter(|held| (1..=8).contains(held))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(bytes: &[&[u8]]) -> Option<(u32, u32)> {
        let mut file = bytes.concat();
        file.resize(file.len() + 40, 0); // What follows doesn't matter.
        read(&mut Cursor::new(file)).map(|(size, _)| (size.width, size.height))
    }

    /// What a camera writes about a photo, among other things how it was held.
    fn camera(orientation: u8, big_endian: bool) -> Vec<u8> {
        let content: &[&[u8]] = match big_endian {
            true => &[
                b"Exif\0\0MM\0*\0\0\0\x08\0\x02\x01\x0F\0\x02\0\0\0\x01\0\0\0\0\x01\x12\0\x03\0\0\0\x01\0",
                &[orientation],
                b"\0\0",
            ],
            false => &[b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0", &[orientation], b"\0\0\0"],
        };
        let content = content.concat();
        [b"\xFF\xE1", &(content.len() as u16 + 2).to_be_bytes()[..], &content].concat()
    }

    /// 1920 x 1080, with a table before it that looks similar.
    const FRAME: &[u8] = b"\xFF\xC4\x00\x07\x08\x00\x01\x00\x01\xFF\xC0\x00\x11\x08\x04\x38\x07\x80\x03";

    #[test]
    fn every_kind_of_image_is_measured() {
        let png = size(&[b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", &3840u32.to_be_bytes(), &2160u32.to_be_bytes()]);
        assert_eq!(png, Some((3840, 2160)));
        let bmp = |height: i32| {
            size(&[b"BM............", &40u32.to_le_bytes(), &1200u32.to_le_bytes(), &height.to_le_bytes()])
        };
        assert_eq!((bmp(1600), bmp(-1600)), (Some((1200, 1600)), Some((1200, 1600))), "from bottom to top or not");
        assert_eq!(size(&[b"BM............\x0C\0\0\0\x80\x02\xE0\x01"]), Some((640, 480)), "as in OS/2");
        assert_eq!(size(&[b"RIFF....WEBPVP8X........\x7F\x07\0\x37\x04\0"]), Some((1920, 1080)));
        let lossless = (1919u32 | 1079 << 14).to_le_bytes();
        assert_eq!(size(&[b"RIFF....WEBPVP8L....\x2F", &lossless]), Some((1920, 1080)));
        assert_eq!(size(&[b"RIFF....WEBPVP8 .......\x9D\x01\x2A\x80\x07\x38\x04"]), Some((1920, 1080)));
        let jfif = b"\xFF\xE0\x00\x10JFIF\0\x01\x01\0\0\x01\0\x01\0\0";
        assert_eq!(size(&[b"\xFF\xD8", jfif, b"\xFF\xFF", &FRAME[1..]]), Some((1920, 1080)));
        assert_eq!(size(&[b"\xFF\xD8", jfif, b"\0stray", FRAME]), Some((1920, 1080)), "programs don't mind that");
    }

    #[test]
    fn a_photo_is_measured_the_way_it_is_shown() {
        for big_endian in [false, true] {
            for (held, expected, turn) in [
                (1, (1920, 1080), 0),
                (3, (1920, 1080), 2),
                (6, (1080, 1920), 1),
                (8, (1080, 1920), 3),
                (9, (1920, 1080), 0),
            ] {
                let photo = [b"\xFF\xD8", &camera(held, big_endian)[..], FRAME, &[0; 40]].concat();
                assert_eq!((size(&[&photo]), quarters(&photo)), (Some(expected), turn), "{held} {big_endian}");
            }
        }
    }

    #[test]
    fn the_first_note_of_a_camera_counts() {
        let edited = [b"\xFF\xD8", &camera(6, true)[..], &camera(1, false), FRAME, &[0; 40]].concat();
        assert_eq!((size(&[&edited]), quarters(&edited)), (Some((1080, 1920)), 1));
    }

    #[test]
    fn damaged_files_have_no_size() {
        let whole = [b"\xFF\xD8", &camera(6, true)[..], FRAME].concat();
        for length in 0..whole.len() - 2 {
            assert_eq!(read(&mut Cursor::new(&whole[..length])), None, "{length} bytes");
        }
        for file in
            [&b"GIF89a"[..], b"\xFF\xD8\xFF\xDA", b"\xFF\xD8\xFF\xE1\0\x01", b"\xFF\xD8no", b"RIFF....WEBPABCD", b""]
        {
            assert_eq!(size(&[file]), None, "{file:?}");
        }
        assert_eq!(size(&[b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", &0u32.to_be_bytes(), &5u32.to_be_bytes()]), None);
    }

    #[test]
    fn sizes_are_remembered_until_the_file_changes() {
        let dir = crate::testing::TempDir::new();
        let file = dir.path().join("a.png");
        let write = |width, height| std::fs::write(&file, crate::testing::picture(1, width, height)).unwrap();
        let expect = |width, height| Some(Size { width, height });
        let mut sizes = Sizes::default();
        assert_eq!(sizes.of("a", &file, 2000, 1), None);
        assert!(!sizes.news, "a file that can't be opened now may be fine later");
        write(1920, 1080);
        assert_eq!((sizes.of("a", &file, 2000, 1), sizes.news), (expect(1920, 1080), true));
        write(1080, 1920);
        let mut sizes: Sizes = serde_json::from_str(&serde_json::to_string(&sizes).unwrap()).unwrap();
        assert_eq!((sizes.of("a", &file, 2000, 1), sizes.news), (expect(1920, 1080), false));
        assert_eq!((sizes.of("a", &file, 2000, 2), sizes.news), (expect(1080, 1920), true));
        write(3840, 2160);
        assert_eq!(sizes.of("a", &file, 2001, 2), expect(3840, 2160));
        std::fs::write(&file, "damaged").unwrap();
        assert_eq!(sizes.of("b", &file, 7, 1), None);
        write(1920, 1080);
        assert_eq!(sizes.of("b", &file, 7, 1), None, "that, too, is remembered");
        sizes.keep_only(&["b"].into());
        assert_eq!(sizes.of("a", &file, 2001, 2), expect(1920, 1080), "forgotten, so it was measured again");
    }
}
