//! Small previews, decoded in the background and only while they can be seen.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::{mem, ptr, slice, thread};

use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;

use wallpaper_manager::win::Com;
use wallpaper_manager::{Error, Result};

use crate::decode::{Decoder, Size};
use crate::ui;

/// Gets the content of an image file, wherever it is. Runs on another thread.
pub type Reader = Box<dyn FnOnce() -> Result<Arc<Vec<u8>>> + Send>;

/// Gets the finished thumbnails, on other threads.
type Deliver = Arc<dyn Fn(Thumbnail) + Send + Sync>;

/// The files that have been loaded lately, so that none has to be loaded again just because it is to
/// be shown in another size.
#[derive(Default)]
pub struct Contents(Mutex<VecDeque<(String, Arc<Vec<u8>>)>>);

/// How much is kept, in bytes.
const MOST_KEPT: usize = 96 << 20;

impl Contents {
    /// Returns what is there, or else loads and keeps it.
    pub fn get(&self, name: &str, load: impl FnOnce() -> Result<Vec<u8>>) -> Result<Arc<Vec<u8>>> {
        if let Some(content) = self.find(name) {
            return Ok(content);
        }
        let content = Arc::new(load()?);
        let mut kept = self.0.lock().unwrap();
        kept.push_back((name.into(), content.clone()));
        let mut size: usize = kept.iter().map(|(_, content)| content.len()).sum();
        while size > MOST_KEPT {
            size -= kept.pop_front().map_or(size, |(_, content)| content.len());
        }
        Ok(content)
    }

    pub fn find(&self, name: &str) -> Option<Arc<Vec<u8>>> {
        let mut kept = self.0.lock().unwrap();
        let index = kept.iter().position(|(other, _)| other == name)?;
        // What was used last is the last to go.
        let found = kept.remove(index)?;
        let content = found.1.clone();
        kept.push_back(found);
        Some(content)
    }
}

pub struct Thumbnails {
    images: Cell<HIMAGELIST>,
    size: Cell<Size>,
    /// What can be seen beside pictures that aren't as wide as the others.
    ground: Cell<[u8; 4]>,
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
    /// Held while a picture is decoded. That can take a lot of memory, so there are never more than two
    /// at a time, while the others are being loaded.
    decoding: [Mutex<()>; 2],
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
    size: Size,
    ground: [u8; 4],
}

pub struct Thumbnail {
    pub name: String,
    size: Size,
    /// Blue, green, red and opacity of every pixel.
    pixels: Result<Vec<u8>>,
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
        for worker in 0..workers {
            let (queue, deliver) = (queue.clone(), deliver.clone());
            thread::spawn(move || work(&queue, &queue.decoding[worker % 2], &*deliver));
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
            ground: Cell::default(),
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

    pub fn size(&self) -> Size {
        self.size.get()
    }

    /// Starts over with thumbnails of another size. The caller owns the returned image list.
    pub fn resize(&self, width: i32, height: i32) -> HIMAGELIST {
        // SAFETY: creates a new list.
        let images = unsafe { ImageList_Create(width, height, ILC_COLOR32, 1, 32) };
        self.images.set(images);
        self.size.set((width, height));
        self.ground.set(ui::shade(15));
        *self.cache.borrow_mut() = Cache { names: vec![None], ..Cache::default() };
        // SAFETY: the list is ours.
        let _ = unsafe { ImageList_SetImageCount(images, 1) };
        self.put(0, &ui::shade(27).repeat((width * height) as usize));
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

    /// Draws what is in a place of the image list.
    pub fn draw(&self, place: i32, canvas: HDC, left: i32, top: i32) {
        // SAFETY: the list exists since `resize`.
        let _ = unsafe { ImageList_Draw(self.images.get(), place, canvas, left, top, ILD_NORMAL) };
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
        let (size, ground) = (self.size.get(), self.ground.get());
        let mut wanted: Vec<_> = missing.map(|(name, read)| Request { name, read, size, ground }).collect();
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

fn work(queue: &Queue, decoding: &Mutex<()>, deliver: &dyn Fn(Thumbnail)) {
    let _com = Com::new();
    let Ok(decoder) = Decoder::new() else { return };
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
        let Request { name, read, size, ground } = request;
        let pixels = read().and_then(|content| {
            let _turn = decoding.lock().unwrap();
            make_small(&decoder, &content, size, ground)
        });
        deliver(Thumbnail { name, size, pixels, origin: queue.number });
    }
}

/// Decodes an image and makes it as small as the thumbnail. A wide one covers it, even if a bit of
/// it is cut off. Of an upright or an extremely wide one, that would leave too little, so it is
/// shown whole.
fn make_small(decoder: &Decoder, content: &[u8], size: Size, ground: [u8; 4]) -> Result<Vec<u8>> {
    let scale = |full: Size| {
        let factors = (f64::from(size.0) / f64::from(full.0), f64::from(size.1) / f64::from(full.1));
        let ratio = f64::from(full.0) / f64::from(full.1);
        if (1.0..20.0).contains(&ratio) { factors.0.max(factors.1) } else { factors.0.min(factors.1) }
    };
    let picture = decoder.decode(content, scale).map_err(|error| Error::new(error.message()))?;
    Ok(picture.centered(size, ground))
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::*;
    use crate::decode;
    use crate::decode::tests::{bitmap, letters};

    /// The thumbnail as rows of letters. What is behind a picture is a dot.
    fn thumbnail_of(content: &[u8], size: Size) -> Vec<String> {
        let _com = Com::new();
        letters(&make_small(&Decoder::new().unwrap(), content, size, [0xF0, 0xF0, 0xF0, 0xFF]).unwrap(), size.0)
    }

    fn red() -> Arc<Vec<u8>> {
        Arc::new(decode::tests::red())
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
    fn deliver(thumbnails: &Thumbnails, name: &str, pixels: Result<Vec<u8>>) -> bool {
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
    fn contents_are_loaded_once_and_the_oldest_make_room() {
        let contents = Contents::default();
        let loads = Cell::new(0);
        let get = |name: &str, size: usize| {
            let load = || {
                loads.set(loads.get() + 1);
                Ok(vec![0; size])
            };
            contents.get(name, load).unwrap().len()
        };
        assert_eq!((get("a", 40 << 20), get("b", 40 << 20), get("a", 1)), (40 << 20, 40 << 20, 40 << 20));
        assert_eq!(loads.get(), 2);
        get("c", 40 << 20);
        assert_eq!((get("a", 1), get("c", 1), loads.get()), (40 << 20, 40 << 20, 3), "b had to go");
        assert_eq!((get("b", 5), get("huge", 200 << 20), get("b", 6)), (5, 200 << 20, 6), "too large to be kept");
        assert!(contents.get("d", || Err(Error::Cancelled)).is_err());
        assert_eq!(get("d", 7), 7, "a failure isn't kept");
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
