//! Small previews, decoded in the background and only while they can be seen.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::{fs, mem, ptr, slice, thread};

use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Controls::*;
use windows::core::Result;

use wallpaper_manager::win::Com;

/// Two are enough to fill the window quickly without slowing down anything else.
const WORKERS: usize = 2;

pub struct Thumbnails {
    images: Cell<HIMAGELIST>,
    size: Cell<(i32, i32)>,
    cache: RefCell<Cache>,
    queue: Arc<Queue>,
}

/// Which picture is where in the image list. Place 0 is the placeholder.
#[derive(Default)]
struct Cache {
    places: HashMap<String, usize>,
    names: Vec<Option<String>>,
    visible: HashSet<String>,
    broken: HashSet<String>,
    hand: usize,
}

#[derive(Default)]
struct Queue {
    wanted: Mutex<Vec<Request>>,
    filled: Condvar,
}

struct Request {
    name: String,
    file: PathBuf,
    size: (i32, i32),
}

pub struct Thumbnail {
    pub name: String,
    size: (i32, i32),
    /// Blue, green, red and opacity of every pixel, or None if the file can't be read.
    pixels: Option<Vec<u8>>,
}

impl Thumbnails {
    /// `deliver` is called from other threads.
    pub fn new(deliver: impl Fn(Thumbnail) + Clone + Send + 'static) -> Self {
        let queue = Arc::new(Queue::default());
        for _ in 0..WORKERS {
            let (queue, deliver) = (queue.clone(), deliver.clone());
            thread::spawn(move || work(&queue, deliver));
        }
        Thumbnails { images: Cell::default(), size: Cell::default(), cache: RefCell::default(), queue }
    }

    /// Starts over with thumbnails of another size. The caller owns the returned image list.
    pub fn resize(&self, width: i32, height: i32) -> HIMAGELIST {
        // SAFETY: creates a new list.
        let images = unsafe { ImageList_Create(width, height, ILC_COLOR32, 1, 32) };
        self.images.set(images);
        self.size.set((width, height));
        *self.cache.borrow_mut() = Cache { names: vec![None], ..Cache::default() };
        // SAFETY: the list is ours.
        let _ = unsafe { ImageList_SetImageCount(images, 1) };
        self.put(0, &[0xE4, 0xE4, 0xE4, 0xFF].repeat((width * height) as usize));
        images
    }

    /// Lets everything be loaded again, because files may have been replaced by newer versions.
    pub fn forget(&self) {
        let mut cache = self.cache.borrow_mut();
        cache.places.clear();
        cache.broken.clear();
        cache.names.fill(None);
    }

    /// Where a thumbnail is in the image list. None while it isn't there yet.
    pub fn place(&self, name: &str) -> Option<i32> {
        let cache = self.cache.borrow();
        let placeholder = cache.broken.contains(name).then_some(0);
        cache.places.get(name).map(|place| *place as i32).or(placeholder)
    }

    /// Says which images can be seen. Those without a thumbnail are loaded, and nothing else.
    pub fn show(&self, visible: Vec<(String, PathBuf)>) {
        let mut cache = self.cache.borrow_mut();
        cache.visible = visible.iter().map(|(name, _)| name.clone()).collect();
        // There must be room for everything that is visible and then some.
        let count = (visible.len() * 2).max(60) + 1;
        if cache.names.len() < count {
            cache.names.resize(count, None);
            // SAFETY: the list exists since `resize`.
            let _ = unsafe { ImageList_SetImageCount(self.images.get(), count as u32) };
        }
        let missing =
            visible.into_iter().filter(|(name, _)| !cache.places.contains_key(name) && !cache.broken.contains(name));
        let mut wanted: Vec<_> = missing.map(|(name, file)| Request { name, file, size: self.size.get() }).collect();
        wanted.reverse(); // The workers take them from the end.
        *self.queue.wanted.lock().unwrap() = wanted;
        self.queue.filled.notify_all();
    }

    /// Takes in a loaded thumbnail. False if it is of no use any more.
    pub fn store(&self, thumbnail: Thumbnail) -> bool {
        let mut cache = self.cache.borrow_mut();
        if thumbnail.size != self.size.get() || cache.places.contains_key(&thumbnail.name) {
            return false;
        }
        let Some(pixels) = thumbnail.pixels else {
            cache.broken.insert(thumbnail.name);
            return false;
        };
        // Reuse the next place whose picture isn't visible.
        let count = cache.names.len();
        if count < 2 {
            return false; // There is only the placeholder yet.
        }
        for _ in 0..count {
            cache.hand = cache.hand % (count - 1) + 1;
            let hand = cache.hand;
            if cache.names[hand].as_ref().is_none_or(|name| !cache.visible.contains(name)) {
                if let Some(old) = cache.names[hand].replace(thumbnail.name.clone()) {
                    cache.places.remove(&old);
                }
                cache.places.insert(thumbnail.name, hand);
                self.put(hand, &pixels);
                return true;
            }
        }
        false
    }

    fn put(&self, place: usize, pixels: &[u8]) {
        let (width, height) = self.size.get();
        let header = BITMAPINFOHEADER {
            biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // From top to bottom.
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let info = BITMAPINFO { bmiHeader: header, ..Default::default() };
        let mut bits = ptr::null_mut();
        // SAFETY: the bitmap has room for width * height pixels of 4 bytes, which is what
        // `pixels` holds.
        unsafe {
            if let Ok(bitmap) = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                slice::from_raw_parts_mut(bits.cast::<u8>(), pixels.len()).copy_from_slice(pixels);
                let _ = ImageList_Replace(self.images.get(), place as i32, bitmap, None);
                let _ = DeleteObject(bitmap.into());
            }
        }
    }
}

fn work(queue: &Queue, deliver: impl Fn(Thumbnail)) {
    let _com = Com::new();
    // SAFETY: COM is initialised on this thread.
    let factory: Result<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) };
    let Ok(factory) = factory else { return };
    loop {
        let mut wanted = queue.wanted.lock().unwrap();
        let request = loop {
            match wanted.pop() {
                Some(request) => break request,
                None => wanted = queue.filled.wait(wanted).unwrap(),
            }
        };
        drop(wanted);
        let pixels = load(&factory, &request.file, request.size).ok();
        deliver(Thumbnail { name: request.name, size: request.size, pixels });
    }
}

/// Decodes an image, scaled to cover the thumbnail and cropped to its shape.
fn load(factory: &IWICImagingFactory, file: &Path, (width, height): (i32, i32)) -> Result<Vec<u8>> {
    // Windows would keep the file open meanwhile, and then nobody could delete it.
    let content = fs::read(file)?;
    // SAFETY: `content` outlives the stream, and `pixels` has the size that CopyPixels is told.
    unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(&content)?;
        let decoder = factory.CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut full_width, mut full_height) = (0, 0);
        frame.GetSize(&mut full_width, &mut full_height)?;
        let scale = f64::max(f64::from(width) / f64::from(full_width), f64::from(height) / f64::from(full_height));
        let scaled = |full: u32, least: i32| ((f64::from(full) * scale).round() as i32).max(least);
        let (scaled_width, scaled_height) = (scaled(full_width, width), scaled(full_height, height));

        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&frame, scaled_width as u32, scaled_height as u32, WICBitmapInterpolationModeFant)?;
        let clipper = factory.CreateBitmapClipper()?;
        let (x, y) = ((scaled_width - width) / 2, (scaled_height - height) / 2);
        clipper.Initialize(&scaler, &WICRect { X: x, Y: y, Width: width, Height: height })?;
        let converter = factory.CreateFormatConverter()?;
        let (format, dither, palette) =
            (&GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom);
        converter.Initialize(&clipper, format, dither, None, 0.0, palette)?;
        let mut pixels = vec![0; (width * height * 4) as usize];
        converter.CopyPixels(ptr::null(), width as u32 * 4, &mut pixels)?;
        Ok(pixels)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::os::windows::fs::OpenOptionsExt;

    use super::*;

    /// The right to delete a file.
    const DELETE: u32 = 0x1_0000;

    #[test]
    fn thumbnails_can_be_forgotten() {
        let thumbnails = Thumbnails::new(|_| {});
        thumbnails.resize(2, 1);
        thumbnails.show(Vec::new());
        let thumbnail = |name: &str, pixels| Thumbnail { name: name.into(), size: (2, 1), pixels };
        assert!(thumbnails.store(thumbnail("good.png", Some(vec![0; 8]))));
        thumbnails.store(thumbnail("broken.png", None));
        assert_eq!((thumbnails.place("good.png"), thumbnails.place("broken.png")), (Some(1), Some(0)));

        thumbnails.forget();
        assert_eq!((thumbnails.place("good.png"), thumbnails.place("broken.png")), (None, None));
        assert!(thumbnails.store(thumbnail("good.png", Some(vec![0; 8]))));
    }

    #[test]
    fn a_file_can_be_deleted_while_its_thumbnail_is_made() {
        // The smallest image there is: one red pixel.
        let mut bitmap = b"BM\x3A\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x18\0".to_vec();
        bitmap.resize(54, 0);
        bitmap.extend([0, 0, 0xFF, 0]);
        let file = std::env::temp_dir().join(format!("thumbnail-{}.bmp", std::process::id()));
        fs::write(&file, bitmap).unwrap();

        // Windows lets nobody open a file that is being deleted unless they don't mind.
        let deleting = File::options().access_mode(DELETE).open(&file).unwrap();
        let _com = Com::new();
        // SAFETY: COM is initialised.
        let factory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let pixels = load(&factory, &file, (2, 1));
        drop(deleting);
        fs::remove_file(&file).unwrap();
        assert_eq!(pixels.unwrap(), [0, 0, 0xFF, 0xFF].repeat(2));
    }
}
