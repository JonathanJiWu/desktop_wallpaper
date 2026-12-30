//! Small previews, decoded in the background and only while they can be seen.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::{mem, ptr, slice, thread};

use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Controls::*;
use windows::core::Result;

use wallpaper_manager::win::Com;
use wallpaper_manager::{Error, picture};

/// Gets the content of an image file, wherever it is. Runs on another thread.
pub type Reader = Box<dyn FnOnce() -> wallpaper_manager::Result<Vec<u8>> + Send>;

/// Gets the finished thumbnails, on other threads.
type Deliver = Arc<dyn Fn(Thumbnail) + Send + Sync>;

pub struct Thumbnails {
    images: Cell<HIMAGELIST>,
    size: Cell<(i32, i32)>,
    cache: RefCell<Cache>,
    workers: usize,
    deliver: Deliver,
    queue: RefCell<Arc<Queue>>,
}

/// Which picture is where in the image list. Place 0 is the placeholder.
#[derive(Default)]
struct Cache {
    places: HashMap<String, usize>,
    names: Vec<Option<String>>,
    visible: HashSet<String>,
    /// Those that couldn't be loaded, and whether there is hope that they can be later.
    broken: HashMap<String, bool>,
    hand: usize,
}

#[derive(Default)]
struct Queue {
    number: u32,
    work: Mutex<Work>,
    changed: Condvar,
}

#[derive(Default)]
struct Work {
    wanted: Vec<Request>,
    /// What the workers have taken and what hasn't been stored yet.
    under_way: HashSet<String>,
    closed: bool,
}

struct Request {
    name: String,
    read: Reader,
    size: (i32, i32),
}

pub struct Thumbnail {
    pub name: String,
    size: (i32, i32),
    /// Blue, green, red and opacity of every pixel.
    pixels: wallpaper_manager::Result<Vec<u8>>,
    /// The number of the queue it comes from.
    origin: u32,
}

impl Thumbnail {
    /// Why it couldn't be loaded.
    pub fn problem(&self) -> Option<&Error> {
        self.pixels.as_ref().err().filter(|error| **error != Error::Cancelled)
    }
}

impl Queue {
    /// Creates a queue with its own workers.
    fn start(number: u32, workers: usize, deliver: &Deliver) -> Arc<Queue> {
        let queue = Arc::new(Queue { number, ..Queue::default() });
        for _ in 0..workers {
            let (queue, deliver) = (queue.clone(), deliver.clone());
            thread::spawn(move || work(&queue, &*deliver));
        }
        queue
    }

    /// Lets the workers go when they are done with what they are doing.
    fn close(&self) {
        self.work.lock().unwrap().closed = true;
        self.changed.notify_all();
    }
}

impl Drop for Thumbnails {
    fn drop(&mut self) {
        self.queue.borrow().close();
    }
}

impl Thumbnails {
    /// `deliver` is called from other threads, of which there are `workers`.
    pub fn new(workers: usize, deliver: impl Fn(Thumbnail) + Send + Sync + 'static) -> Self {
        let deliver: Deliver = Arc::new(deliver);
        let queue = RefCell::new(Queue::start(0, workers, &deliver));
        Thumbnails {
            images: Cell::default(),
            size: Cell::default(),
            cache: RefCell::default(),
            workers,
            deliver,
            queue,
        }
    }

    /// Forgets what is still wanted and what has failed, for something else will be shown. The new
    /// workers don't have to wait for the old ones, who may be stuck with a server that doesn't
    /// answer.
    pub fn restart(&self) {
        let number = self.queue.borrow().number + 1;
        self.queue.replace(Queue::start(number, self.workers, &self.deliver)).close();
        self.cache.borrow_mut().broken.clear();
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
        let placeholder = cache.broken.contains_key(name).then_some(0);
        cache.places.get(name).map(|place| *place as i32).or(placeholder)
    }

    /// Says which images can be seen. Those without a thumbnail are loaded, and nothing else.
    pub fn show(&self, visible: Vec<(String, Reader)>) {
        let mut cache = self.cache.borrow_mut();
        cache.visible = visible.iter().map(|(name, _)| name.clone()).collect();
        // There must be room for everything that is visible and then some.
        let count = (visible.len() * 2).max(60) + 1;
        if cache.names.len() < count {
            cache.names.resize(count, None);
            // SAFETY: the list exists since `resize`.
            let _ = unsafe { ImageList_SetImageCount(self.images.get(), count as u32) };
        }
        let Cache { visible: now_visible, broken, .. } = &mut *cache;
        broken.retain(|name, there_is_hope| !*there_is_hope || now_visible.contains(name));
        let queue = self.queue.borrow();
        let mut work = queue.work.lock().unwrap();
        let is_missing = |name: &String| {
            !cache.places.contains_key(name) && !cache.broken.contains_key(name) && !work.under_way.contains(name)
        };
        let missing = visible.into_iter().filter(|(name, _)| is_missing(name));
        let mut wanted: Vec<_> = missing.map(|(name, read)| Request { name, read, size: self.size.get() }).collect();
        wanted.reverse(); // The workers take them from the end.
        work.wanted = wanted;
        queue.changed.notify_all();
    }

    /// Takes in a loaded thumbnail. False if there is nothing new to be seen.
    pub fn store(&self, thumbnail: Thumbnail) -> bool {
        let queue = self.queue.borrow();
        let is_current = thumbnail.origin == queue.number;
        if is_current {
            queue.work.lock().unwrap().under_way.remove(&thumbnail.name);
        }
        let mut cache = self.cache.borrow_mut();
        if thumbnail.size != self.size.get() {
            // The size has changed meanwhile. Painting it will show that it is missing.
            return is_current;
        }
        if cache.places.contains_key(&thumbnail.name) {
            return false;
        }
        let pixels = match thumbnail.pixels {
            Ok(pixels) => pixels,
            Err(_) if !is_current => return false,
            // It may be wanted again by now. If so, painting it will show that it is missing.
            Err(Error::Cancelled) => return true,
            Err(error) => {
                let there_is_hope = matches!(error, Error::Offline(_) | Error::RateLimited { .. });
                cache.broken.insert(thumbnail.name, there_is_hope);
                return false;
            }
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

fn work(queue: &Queue, deliver: &dyn Fn(Thumbnail)) {
    let _com = Com::new();
    // SAFETY: COM is initialised on this thread.
    let factory: Result<IWICImagingFactory> =
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) };
    let Ok(factory) = factory else { return };
    loop {
        let mut work = queue.work.lock().unwrap();
        let request = loop {
            if work.closed {
                return;
            }
            match work.wanted.pop() {
                Some(request) => break request,
                None => work = queue.changed.wait(work).unwrap(),
            }
        };
        work.under_way.insert(request.name.clone());
        drop(work);
        let decode =
            |content: Vec<u8>| decode(&factory, &content, request.size).map_err(|error| Error::new(error.message()));
        let pixels = (request.read)().and_then(decode);
        deliver(Thumbnail { name: request.name, size: request.size, pixels, origin: queue.number });
    }
}

/// What is behind upright pictures.
const BACKGROUND: [u8; 4] = [0xF0, 0xF0, 0xF0, 0xFF];

/// Decodes an image and makes it as small as the thumbnail. A wide one covers it, even if a bit of
/// it is cut off. Of an upright or an extremely wide one, that would leave too little, so it is
/// shown whole.
fn decode(factory: &IWICImagingFactory, content: &[u8], (width, height): (i32, i32)) -> Result<Vec<u8>> {
    // Windows shows photos the way the camera was held.
    let quarters = picture::quarters(content);
    let turned = |(width, height): (i32, i32)| if quarters % 2 == 1 { (height, width) } else { (width, height) };
    // SAFETY: `content` outlives the stream, and `pixels` has the size that CopyPixels is told.
    let (pixels, saved) = unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(content)?;
        let decoder = factory.CreateDecoderFromStream(&stream, ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (mut full_width, mut full_height) = (0, 0);
        frame.GetSize(&mut full_width, &mut full_height)?;
        let full = (full_width as i32, full_height as i32);
        let (shown_width, shown_height) = turned(full);
        let factors = (f64::from(width) / f64::from(shown_width), f64::from(height) / f64::from(shown_height));
        let ratio = f64::from(shown_width) / f64::from(shown_height);
        let scale = if (1.0..20.0).contains(&ratio) { factors.0.max(factors.1) } else { factors.0.min(factors.1) };
        let scaled = |length: i32| ((f64::from(length) * scale).round() as i32).max(1);
        let saved = (scaled(full.0), scaled(full.1));

        let scaler = factory.CreateBitmapScaler()?;
        scaler.Initialize(&frame, saved.0 as u32, saved.1 as u32, WICBitmapInterpolationModeFant)?;
        let converter = factory.CreateFormatConverter()?;
        let (format, dither, palette) =
            (&GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom);
        converter.Initialize(&scaler, format, dither, None, 0.0, palette)?;
        let mut pixels = vec![0; (saved.0 * saved.1 * 4) as usize];
        converter.CopyPixels(ptr::null(), saved.0 as u32 * 4, &mut pixels)?;
        (pixels, saved)
    };

    // Turn it, and put it in the middle.
    let shown = turned(saved);
    let mut thumbnail = BACKGROUND.repeat((width * height) as usize);
    for (index, pixel) in (0..).zip(thumbnail.as_chunks_mut::<4>().0) {
        let (x, y) = (index % width + (shown.0 - width) / 2, index / width + (shown.1 - height) / 2);
        if (0..shown.0).contains(&x) && (0..shown.1).contains(&y) {
            let (column, row) = match quarters {
                1 => (y, saved.1 - 1 - x),
                2 => (saved.0 - 1 - x, saved.1 - 1 - y),
                3 => (saved.0 - 1 - y, x),
                _ => (x, y),
            };
            let start = ((row * saved.0 + column) * 4) as usize;
            pixel.copy_from_slice(&pixels[start..start + 4]);
        }
    }
    Ok(thumbnail)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::*;

    /// The smallest image there is: one red pixel.
    fn red() -> Vec<u8> {
        let mut bitmap = b"BM\x3A\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x01\0\0\0\x01\0\0\0\x01\0\x18\0".to_vec();
        bitmap.resize(54, 0);
        bitmap.extend([0, 0, 0xFF, 0]);
        bitmap
    }

    /// A bitmap of 24 bits per pixel from rows of colors, in which every letter is a pixel.
    fn bitmap(rows: &[&str]) -> Vec<u8> {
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

    /// The thumbnail in the same way. What is behind a picture is a dot.
    fn thumbnail_of(content: &[u8], size: (i32, i32)) -> Vec<String> {
        let _com = Com::new();
        // SAFETY: COM is initialised.
        let factory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }.unwrap();
        let pixels = decode(&factory, content, size).unwrap();
        let to_letter = |pixel: &[u8]| match pixel {
            // Photos are never exact.
            [..9, ..9, 0xF7..=0xFF, 0xFF] => 'r',
            [..9, 0xF7..=0xFF, ..9, 0xFF] => 'g',
            [0xF7..=0xFF, ..9, ..9, 0xFF] => 'b',
            [0xF0, 0xF0, 0xF0, 0xFF] => '.',
            _ => '?',
        };
        pixels.chunks(size.0 as usize * 4).map(|row| row.chunks(4).map(to_letter).collect()).collect()
    }

    #[test]
    fn wide_pictures_cover_the_thumbnail_and_upright_ones_are_shown_whole() {
        assert_eq!(thumbnail_of(&bitmap(&["rrggggbb", "rrggggbb"]), (4, 2)), ["gggg", "gggg"]);
        assert_eq!(thumbnail_of(&bitmap(&["rr", "gg", "bb", "bb"]), (6, 4)), ["..rr..", "..gg..", "..bb..", "..bb.."]);
        assert_eq!(thumbnail_of(&bitmap(&["rg", "bb"]), (2, 2)), ["rg", "bb"]);
    }

    #[test]
    fn even_extremely_long_pictures_have_a_thumbnail() {
        let wide = "r".repeat(60_000);
        assert_eq!(thumbnail_of(&bitmap(&[&wide]), (4, 3)), ["....", "rrrr", "...."]);
        let tall = vec!["r"; 60_000];
        assert_eq!(thumbnail_of(&bitmap(&tall), (3, 2)), [".r.", ".r."]);
    }

    #[test]
    fn photos_are_turned_the_way_the_camera_was_held() {
        // Saved as a wide picture, red on the left and blue on the right.
        let mut photo = include_bytes!("../../../tests/photo.jpg").to_vec();
        let held = photo.windows(8).position(|bytes| bytes == [0, 3, 0, 0, 0, 1, 0, 6]).unwrap() + 7;
        for (number, expected) in [
            (6, ["...rr...", "...rr...", "...bb...", "...bb..."]),
            (8, ["...bb...", "...bb...", "...rr...", "...rr..."]),
            (3, ["bbbbrrrr"; 4]),
            (1, ["rrrrbbbb"; 4]),
        ] {
            photo[held] = number;
            assert_eq!(thumbnail_of(&photo, (8, 4)), expected, "{number}");
        }
    }

    fn thumbnails(workers: usize) -> (Thumbnails, Receiver<Thumbnail>) {
        let (deliver, delivered) = channel();
        let thumbnails = Thumbnails::new(workers, move |thumbnail| _ = deliver.send(thumbnail));
        thumbnails.resize(2, 1);
        thumbnails.show(Vec::new());
        (thumbnails, delivered)
    }

    fn wait(delivered: &Receiver<Thumbnail>) -> Thumbnail {
        delivered.recv_timeout(Duration::from_secs(10)).unwrap()
    }

    /// As if the current workers had delivered it.
    fn deliver(thumbnails: &Thumbnails, name: &str, pixels: wallpaper_manager::Result<Vec<u8>>) -> bool {
        let origin = thumbnails.queue.borrow().number;
        thumbnails.store(Thumbnail { name: name.into(), size: (2, 1), pixels, origin })
    }

    #[test]
    fn thumbnails_can_be_forgotten() {
        let (thumbnails, _) = thumbnails(0);
        assert!(deliver(&thumbnails, "good.png", Ok(vec![0; 8])));
        deliver(&thumbnails, "broken.png", Err(Error::new("broken")));
        assert_eq!((thumbnails.place("good.png"), thumbnails.place("broken.png")), (Some(1), Some(0)));

        thumbnails.restart();
        assert_eq!((thumbnails.place("good.png"), thumbnails.place("broken.png")), (Some(1), None));
        thumbnails.forget();
        assert_eq!((thumbnails.place("good.png"), thumbnails.place("broken.png")), (None, None));
        assert!(deliver(&thumbnails, "good.png", Ok(vec![0; 8])));
    }

    #[test]
    fn what_failed_for_lack_of_a_connection_is_tried_again_when_it_comes_back_into_view() {
        let (thumbnails, _) = thumbnails(0);
        let look_at = |name: &str| thumbnails.show(vec![(name.into(), Box::new(|| Ok(red())))]);
        look_at("a");
        deliver(&thumbnails, "a", Err(Error::Offline("test".into())));
        deliver(&thumbnails, "damaged", Err(Error::new("damaged")));
        look_at("a");
        assert_eq!(thumbnails.place("a"), Some(0), "not over and over");
        look_at("b");
        assert_eq!((thumbnails.place("a"), thumbnails.place("damaged")), (None, Some(0)));
    }

    #[test]
    fn workers_that_are_stuck_do_not_hold_up_what_comes_next() {
        let (thumbnails, delivered) = thumbnails(2);
        let (go_on, gate) = channel::<()>();
        let gate = Arc::new(Mutex::new(gate));
        let stuck = |name: &str| -> (String, Reader) {
            let gate = gate.clone();
            (name.into(), Box::new(move || gate.lock().unwrap().recv().map(|()| red()).map_err(|_| Error::Cancelled)))
        };
        thumbnails.show(vec![stuck("a"), stuck("b")]);
        while thumbnails.queue.borrow().work.lock().unwrap().under_way.len() < 2 {
            thread::sleep(Duration::from_millis(1));
        }
        thumbnails.restart();
        thumbnails.show(vec![("c".into(), Box::new(|| Ok(red()))), ("a".into(), Box::new(|| Ok(red())))]);
        let mut names = [wait(&delivered), wait(&delivered)].map(|thumbnail| thumbnail.name);
        names.sort();
        assert_eq!(names, ["a", "c"]);
        // What the others still deliver in the end does no harm.
        drop(go_on);
        let late = wait(&delivered);
        assert!(thumbnails.queue.borrow().work.lock().unwrap().under_way.contains("a"));
        assert!(!thumbnails.store(late));
        assert!(thumbnails.queue.borrow().work.lock().unwrap().under_way.contains("a"));
    }

    #[test]
    fn a_visible_image_is_read_and_decoded_once() {
        let (thumbnails, delivered) = thumbnails(2);
        let (go_on, gate) = channel::<()>();
        let slowly: Reader = Box::new(move || gate.recv().map(|()| red()).map_err(|_| Error::Cancelled));
        thumbnails.show(vec![("a".into(), slowly)]);
        while thumbnails.queue.borrow().work.lock().unwrap().under_way.is_empty() {
            thread::sleep(Duration::from_millis(1));
        }
        // It is still visible, but already on its way.
        thumbnails.show(vec![("a".into(), Box::new(|| panic!("twice"))), ("b".into(), Box::new(|| Ok(red())))]);
        let second = wait(&delivered);
        assert_eq!(
            (second.name.as_str(), second.pixels.as_deref()),
            ("b", Ok([0, 0, 0xFF, 0xFF].repeat(2).as_slice()))
        );
        go_on.send(()).unwrap();
        let first = wait(&delivered);
        assert_eq!(first.name, "a");
        thumbnails.show(vec![("a".into(), Box::new(|| panic!("not stored yet, but there")))]);
        assert!(thumbnails.store(first));
        thumbnails.show(vec![("a".into(), Box::new(|| panic!("in its place")))]);
        assert!(delivered.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn what_was_cancelled_can_be_loaded_again_but_not_what_failed() {
        let (thumbnails, delivered) = thumbnails(1);
        for (name, error) in [("cancelled", Error::Cancelled), ("failed", Error::new("no"))] {
            thumbnails.show(vec![(name.into(), Box::new(move || Err(error)))]);
            assert_eq!(thumbnails.store(wait(&delivered)), name == "cancelled");
        }
        assert_eq!((thumbnails.place("cancelled"), thumbnails.place("failed")), (None, Some(0)));
    }

    #[test]
    fn the_workers_end_with_the_thumbnails() {
        let (thumbnails, delivered) = thumbnails(3);
        drop(thumbnails);
        // Each worker has its own way to deliver. When all are gone, nothing can come any more.
        assert!(matches!(
            delivered.recv_timeout(Duration::from_secs(10)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}
