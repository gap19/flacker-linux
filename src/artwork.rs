//! Two-worker prioritized artwork cache with shared textures, content deduplication and
//! event-driven wakeups. Small views share one thumbnail size, so switching between albums,
//! artists, the feature strip and the player reuses the same decoded texture.
use crate::{flac, model::Track, storage};
use gtk::{gdk, gdk_pixbuf, gio, glib, prelude::*};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
};

#[derive(Clone)]
enum Source {
    Track(Box<Track>, bool),
    File(PathBuf),
}
struct Job {
    key: String,
    source: Source,
    size: i32,
    warm: bool,
}
struct JobQueue {
    visible: VecDeque<Job>,
    warming: VecDeque<Job>,
    closed: bool,
}
/// Edge of the shared thumbnail used by grids, cards, the feature strip and the dock.
pub const THUMB: i32 = 200;
/// Memory for unique decoded textures; warming stops earlier so visible requests keep room.
const BUDGET: usize = 160 * 1024 * 1024;
const WARM_BUDGET: usize = 96 * 1024 * 1024;
const WORKERS: usize = 2;
struct Pixels {
    bytes: glib::Bytes,
    width: i32,
    height: i32,
    stride: i32,
    alpha: bool,
    path: Option<PathBuf>,
    hash: [u8; 32],
}
struct Cached {
    key: String,
    texture: Option<gdk::Texture>,
    hash: Option<[u8; 32]>,
    path: Option<PathBuf>,
    generation: u64,
}
pub struct ArtCache {
    textures: VecDeque<Cached>,
    /// Key -> generation index for O(1) lookup without scanning the LRU deque.
    index: HashMap<String, u64>,
    /// Content hash -> (shared texture, reference count, byte size).
    shared: HashMap<[u8; 32], (gdk::Texture, usize, usize)>,
    bytes: usize,
    waiting: Vec<(glib::WeakRef<gtk::Picture>, String)>,
    queued: VecDeque<Job>,
    warming: VecDeque<Job>,
    generation: u64,
    inflight: HashSet<String>,
    worker_queue: Arc<(Mutex<JobQueue>, Condvar)>,
    results: mpsc::Receiver<(String, bool, Option<Pixels>)>,
    export: Option<String>,
    pub revision: u64,
    /// Device pixels per logical pixel; covers are decoded at the size actually drawn.
    scale: i32,
}
impl Default for ArtCache {
    fn default() -> Self {
        let worker_queue = Arc::new((
            Mutex::new(JobQueue {
                visible: VecDeque::new(),
                warming: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let (tx, results) = mpsc::channel();
        for i in 0..WORKERS {
            let queue = worker_queue.clone();
            let tx = tx.clone();
            std::thread::Builder::new()
                .name(format!("flacker-art-{i}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (mutex, cvar) = &*queue;
                            let mut q = mutex.lock().unwrap();
                            while q.visible.is_empty() && q.warming.is_empty() && !q.closed {
                                q = cvar.wait(q).unwrap();
                            }
                            if q.closed {
                                break;
                            }
                            q.visible.pop_front().or_else(|| q.warming.pop_front())
                        };
                        let Some(job) = job else { continue };
                        let result = decode_thumb(&job);
                        if tx.send((job.key, job.warm, result)).is_err() {
                            break;
                        }
                        crate::wake::rearm();
                    }
                })
                .ok();
        }
        Self {
            textures: VecDeque::new(),
            index: HashMap::new(),
            shared: HashMap::new(),
            bytes: 0,
            waiting: Vec::new(),
            queued: VecDeque::new(),
            warming: VecDeque::new(),
            generation: 0,
            inflight: HashSet::new(),
            worker_queue,
            results,
            export: None,
            revision: 0,
            scale: 1,
        }
    }
}
impl Drop for ArtCache {
    fn drop(&mut self) {
        let (mutex, cvar) = &*self.worker_queue;
        if let Ok(mut q) = mutex.lock() {
            q.closed = true;
            q.visible.clear();
            q.warming.clear();
            cvar.notify_all();
        }
    }
}
impl ArtCache {
    fn key(track: &Track, embedded: bool, size: i32) -> String {
        format!(
            "{}:{}:{size}:{embedded}",
            track.path.display(),
            track.modified
        )
    }
    /// Follow the display scale (HiDPI). Returns true when it changed, so callers can redraw.
    pub fn set_scale(&mut self, scale: i32) -> bool {
        let scale = scale.clamp(1, 3);
        if self.scale == scale {
            return false;
        }
        self.scale = scale;
        // Covers decoded for the old scale stay usable until replaced; new requests use the
        // new size, and the warm-up decodes the shared thumbnail again.
        true
    }
    /// The decoded edge for a cover shown `size` logical pixels wide.
    fn pixels(&self, size: i32) -> i32 {
        (size.clamp(32, 720) * self.scale).min(1440)
    }
    pub fn request(&mut self, picture: &gtk::Picture, track: &Track, embedded: bool, size: i32) {
        let size = self.pixels(size);
        self.request_job(
            picture,
            Job {
                key: Self::key(track, embedded, size),
                source: Source::Track(Box::new(track.clone()), embedded),
                size,
                warm: false,
            },
        );
    }
    /// Decode every given cover at the shared thumbnail size in the background.
    /// Entries already refreshed in this generation are skipped; older ones are
    /// decoded again so artwork changed on disk replaces the cached texture.
    pub fn warm(&mut self, tracks: &[&Track], embedded: bool) {
        self.generation = self.generation.wrapping_add(1);
        self.warming.clear();
        let mut seen = HashSet::new();
        let size = self.pixels(THUMB);
        for track in tracks {
            let key = Self::key(track, embedded, size);
            if seen.insert(key.clone()) {
                self.warming.push_back(Job {
                    key,
                    source: Source::Track(Box::new((*track).clone()), embedded),
                    size,
                    warm: true,
                });
            }
        }
        self.dispatch_workers();
    }
    pub fn request_file(&mut self, picture: &gtk::Picture, path: &Path, size: i32) {
        let size = self.pixels(size);
        self.request_job(
            picture,
            Job {
                key: format!("file:{}:{size}", path.display()),
                source: Source::File(path.into()),
                size,
                warm: false,
            },
        );
    }
    pub fn cancel(&mut self, picture: &gtk::Picture) {
        self.waiting
            .retain(|(w, _)| w.upgrade().is_some_and(|p| p != *picture));
        picture.set_paintable(gdk::Paintable::NONE);
    }
    fn fallback_texture(&self, track: &Track, embedded: bool) -> Option<gdk::Texture> {
        let thumb_key = Self::key(track, embedded, self.pixels(THUMB));
        if self.index.contains_key(&thumb_key) {
            if let Some(tex) = self
                .textures
                .iter()
                .find(|t| t.key == thumb_key)
                .and_then(|t| t.texture.clone())
            {
                return Some(tex);
            }
        }
        let prefix = format!("{}:{}:", track.path.display(), track.modified);
        self.textures
            .iter()
            .find(|t| t.key.starts_with(&prefix) && t.texture.is_some())
            .and_then(|t| t.texture.clone())
    }
    fn request_job(&mut self, picture: &gtk::Picture, job: Job) {
        // Keep the shown image until the new one is ready: no blank flash, and the
        // cover crossfade has an outgoing image to fade from.
        self.waiting
            .retain(|(w, _)| w.upgrade().is_some_and(|p| p != *picture));
        if self.index.contains_key(&job.key) {
            if let Some(i) = self.textures.iter().position(|t| t.key == job.key) {
                let item = self.textures.remove(i).unwrap();
                picture.set_paintable(item.texture.as_ref());
                self.textures.push_front(item);
                return;
            }
        }
        // Seed freshly created pictures (such as the 720px album hero) with an already-cached
        // thumbnail of the same track so the cover and blurred stage appear on frame 0.
        if picture.paintable().is_none() {
            if let Source::Track(ref track, embedded) = job.source {
                if let Some(tex) = self.fallback_texture(track, embedded) {
                    picture.set_paintable(Some(&tex));
                }
            }
        }
        self.waiting.push((picture.downgrade(), job.key.clone()));
        self.enqueue(job);
        self.dispatch_workers();
    }
    fn enqueue(&mut self, job: Job) {
        self.waiting.retain(|(w, _)| w.upgrade().is_some());
        self.queued.retain(|j| {
            self.export.as_ref() == Some(&j.key) || self.waiting.iter().any(|(_, k)| *k == j.key)
        });
        if !self.inflight.contains(&job.key)
            && !self.queued.iter().any(|j| j.key == job.key)
            && self.queued.len() < 512
        {
            self.queued.push_back(job);
        }
    }
    pub fn export(&mut self, track: &Track, embedded: bool) {
        let key = Self::key(track, embedded, 320);
        if self.export.as_ref() != Some(&key) {
            self.revision = self.revision.wrapping_add(1);
        }
        self.export = Some(key.clone());
        if !self.index.contains_key(&key) {
            self.enqueue(Job {
                key,
                source: Source::Track(Box::new(track.clone()), embedded),
                size: 320,
                warm: false,
            });
            self.dispatch_workers();
        }
    }
    pub fn exported(&self) -> Option<PathBuf> {
        self.export
            .as_ref()
            .filter(|k| self.index.contains_key(*k))
            .and_then(|k| self.textures.iter().find(|c| &c.key == k))
            .and_then(|c| c.path.clone())
    }
    fn release_hash(&mut self, hash: Option<[u8; 32]>) {
        if let Some(h) = hash {
            let mut drop_entry = false;
            if let Some((_, count, size_bytes)) = self.shared.get_mut(&h) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.bytes = self.bytes.saturating_sub(*size_bytes);
                    drop_entry = true;
                }
            }
            if drop_entry {
                self.shared.remove(&h);
            }
        }
    }
    pub fn poll(&mut self) {
        while let Ok((key, warm, pixels)) = self.results.try_recv() {
            self.inflight.remove(&key);
            let mut cached = Cached {
                key,
                texture: None,
                hash: None,
                path: None,
                generation: self.generation,
            };
            if let Some(p) = pixels {
                let texture = if let Some((existing, count, _)) = self.shared.get_mut(&p.hash) {
                    *count += 1;
                    existing.clone()
                } else {
                    let pix = gdk_pixbuf::Pixbuf::from_bytes(
                        &p.bytes,
                        gdk_pixbuf::Colorspace::Rgb,
                        p.alpha,
                        8,
                        p.width,
                        p.height,
                        p.stride,
                    );
                    let tex = gdk::Texture::for_pixbuf(&pix);
                    let size_bytes = p.width as usize * p.height as usize * 4;
                    self.shared.insert(p.hash, (tex.clone(), 1, size_bytes));
                    self.bytes += size_bytes;
                    tex
                };
                cached.texture = Some(texture);
                cached.hash = Some(p.hash);
                cached.path = p.path;
            }
            self.waiting.retain(|(w, k)| {
                let Some(p) = w.upgrade() else { return false };
                if *k == cached.key {
                    p.set_paintable(cached.texture.as_ref());
                    false
                } else {
                    true
                }
            });
            if self.export.as_ref() == Some(&cached.key) {
                self.revision = self.revision.wrapping_add(1);
            }
            self.index.insert(cached.key.clone(), cached.generation);
            // A revalidated entry keeps its place in the LRU; a new warm entry
            // is the first candidate for eviction, a visible one the last.
            if let Some(i) = self.textures.iter().position(|t| t.key == cached.key) {
                let old = std::mem::replace(&mut self.textures[i], cached);
                self.release_hash(old.hash);
            } else if warm {
                self.textures.push_back(cached);
            } else {
                self.textures.push_front(cached);
            }
            let mut checked = 0;
            while (self.textures.len() > 4096 || self.bytes > BUDGET)
                && checked < self.textures.len()
            {
                let Some(old) = self.textures.pop_back() else {
                    break;
                };
                if self.export.as_ref() == Some(&old.key) && self.textures.len() > 1 {
                    self.textures.push_front(old);
                    checked += 1;
                    continue;
                }
                self.index.remove(&old.key);
                self.release_hash(old.hash);
            }
        }
        self.dispatch_workers();
    }
    fn dispatch_workers(&mut self) {
        self.waiting.retain(|(w, _)| w.upgrade().is_some());
        let (mutex, cvar) = &*self.worker_queue;
        let mut q = mutex.lock().unwrap();
        let mut notified = false;
        while q.visible.len() < WORKERS * 2 {
            let Some(job) = self.queued.pop_front() else {
                break;
            };
            if self.export.as_ref() != Some(&job.key)
                && !self.waiting.iter().any(|(_, k)| *k == job.key)
            {
                continue;
            }
            self.inflight.insert(job.key.clone());
            q.visible.push_back(job);
            notified = true;
        }
        // Background warming uses workers only when no visible work is waiting.
        while self.bytes < WARM_BUDGET
            && q.visible.is_empty()
            && self.queued.is_empty()
            && q.warming.len() < WORKERS
        {
            let Some(job) = self.warming.pop_front() else {
                break;
            };
            if self.index.get(&job.key) == Some(&self.generation)
                || self.inflight.contains(&job.key)
            {
                continue;
            }
            self.inflight.insert(job.key.clone());
            q.warming.push_back(job);
            notified = true;
        }
        if notified {
            cvar.notify_all();
        }
    }
}
fn decode_thumb(job: &Job) -> Option<Pixels> {
    let (pix, path) = match &job.source {
        Source::Track(t, embedded) => load_cover_pixbuf(t, *embedded, job.size)?,
        Source::File(p) => {
            if p.metadata().ok()?.len() > 64 * 1024 * 1024 {
                return None;
            }
            let (_, w, h) = gdk_pixbuf::Pixbuf::file_info(p)?;
            if w <= 0 || h <= 0 || i64::from(w) * i64::from(h) > 64_000_000 {
                return None;
            }
            let pix = gdk_pixbuf::Pixbuf::from_file_at_scale(p, job.size, job.size, true).ok()?;
            (pix, p.clone())
        }
    };
    let bytes = pix.read_pixel_bytes();
    let width = pix.width();
    let height = pix.height();
    let stride = pix.rowstride();
    let alpha = pix.has_alpha();
    let mut hasher = Sha256::new();
    hasher.update(width.to_le_bytes());
    hasher.update(height.to_le_bytes());
    hasher.update(stride.to_le_bytes());
    hasher.update([u8::from(alpha)]);
    hasher.update(bytes.as_ref());
    let hash: [u8; 32] = hasher.finalize().into();
    Some(Pixels {
        bytes,
        width,
        height,
        stride,
        alpha,
        path: Some(path),
        hash,
    })
}
/// Cover image next to the track (a disc folder) or in the album folder: cover, folder or
/// front, in any letter case, as JPEG, PNG or WebP.
pub fn external(track: &Track) -> Option<PathBuf> {
    const NAMES: [&str; 3] = ["cover", "folder", "front"];
    const EXTENSIONS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
    let mut dirs: Vec<PathBuf> = track
        .path
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .collect();
    let album = track.album_dir();
    if !dirs.contains(&album) {
        dirs.push(album);
    }
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut found: Vec<(usize, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let path = e.path();
                let stem = path.file_stem()?.to_str()?.to_lowercase();
                let ext = path.extension()?.to_str()?.to_lowercase();
                let rank = NAMES.iter().position(|n| *n == stem)?;
                (EXTENSIONS.contains(&ext.as_str()) && path.is_file()).then_some((rank, path))
            })
            .collect();
        found.sort();
        if let Some((_, p)) = found.into_iter().next() {
            return Some(p);
        }
    }
    None
}
fn load_cover_pixbuf(
    track: &Track,
    embedded: bool,
    size: i32,
) -> Option<(gdk_pixbuf::Pixbuf, PathBuf)> {
    let external = external(track);
    let ext_stamp = external
        .as_ref()
        .and_then(|p| p.metadata().ok())
        .and_then(|m| m.modified().ok());
    let cache_identity = match external.as_ref() {
        Some(ext) if !track.has_cover || !embedded => {
            format!("ext:{}:{size}:{ext_stamp:?}", ext.display())
        }
        _ => format!(
            "{}:{}:{size}:{embedded}:{ext_stamp:?}",
            track.path.display(),
            track.modified
        ),
    };
    let digest = format!("{:x}", Sha256::digest(cache_identity));
    let target = storage::cache_dir()
        .join("covers")
        .join(format!("{digest}.png"));
    if target.is_file() {
        if let Ok(pix) = gdk_pixbuf::Pixbuf::from_file_at_scale(&target, size, size, true) {
            return Some((pix, target));
        }
    }
    let embedded_image = || {
        if !track.has_cover {
            return None;
        }
        flac::read_options(&track.path, false, true)
            .ok()
            .and_then(|m| m.picture)
            .and_then(|data| {
                let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(data));
                gdk_pixbuf::Pixbuf::from_stream_at_scale(
                    &stream,
                    size,
                    size,
                    true,
                    gio::Cancellable::NONE,
                )
                .ok()
            })
    };
    let local_image = || {
        external.as_ref().and_then(|p| {
            p.metadata()
                .ok()
                .filter(|m| m.len() < 20 * 1024 * 1024)
                .and_then(|_| gdk_pixbuf::Pixbuf::from_file_at_scale(p, size, size, true).ok())
        })
    };
    let pix = if embedded {
        embedded_image().or_else(local_image)
    } else {
        local_image().or_else(embedded_image)
    }?;
    // Persist with fast PNG compression and return the in-memory pixels directly (no re-decode).
    if let Ok(bytes) = pix.save_to_bufferv("png", &[("compression", "1")]) {
        let _ = storage::cache_write(&target, &bytes);
    }
    Some((pix, target))
}
pub fn prune() {
    let dir = storage::cache_dir().join("covers");
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<_> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file()
                .then_some((e.path(), m.len(), m.modified().ok()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.2);
    for (p, n, _) in files {
        if total <= 256 * 1024 * 1024 {
            break;
        }
        if std::fs::remove_file(p).is_ok() {
            total -= n;
        }
    }
}
pub fn extras(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in walkdir::WalkDir::new(dir)
        .max_depth(6)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !e.file_type().is_dir()
                || (e.depth() == 1
                    && matches!(
                        e.file_name().to_string_lossy().to_lowercase().as_str(),
                        "artwork" | "booklet" | "covers" | "scans" | "images"
                    ))
                || (e.depth() > 1 && !e.file_name().to_string_lossy().starts_with('.'))
        })
        .flatten()
    {
        if e.file_type().is_file()
            && e.path().extension().is_some_and(|e| {
                matches!(
                    e.to_string_lossy().to_lowercase().as_str(),
                    "jpg" | "jpeg" | "png" | "webp" | "tif" | "tiff" | "bmp" | "gif" | "pdf"
                )
            })
        {
            out.push(e.into_path());
        }
    }
    for name in ["album.txt", "album.json"] {
        let p = dir.join(name);
        if p.is_file() {
            out.push(p)
        }
    }
    out.sort();
    out
}
pub fn embedded_original(track: &Track) -> Option<PathBuf> {
    let data = flac::read_options(&track.path, false, true).ok()?.picture?;
    let ext = if data.starts_with(b"\x89PNG") {
        "png"
    } else if data.starts_with(b"RIFF") {
        "webp"
    } else {
        "jpg"
    };
    let path = storage::cache_dir()
        .join("covers")
        .join(format!("original-{:x}.{ext}", Sha256::digest(&data)));
    if !path.is_file() {
        storage::cache_write(&path, &data).ok()?;
    }
    Some(path)
}
