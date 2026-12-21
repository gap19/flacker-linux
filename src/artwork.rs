//! Two-worker prioritized artwork cache with shared textures, content deduplication and
//! event-driven wakeups. Small views share one thumbnail size, so switching between albums,
//! artists, the feature strip and the player reuses the same decoded texture.
use crate::{flac, model::Track, storage};
use gtk::{gdk, gdk_pixbuf, gio, glib, prelude::*};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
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
    blur_bytes: glib::Bytes,
    blur_width: i32,
    blur_height: i32,
    path: Option<PathBuf>,
    hash: [u8; 32],
}
struct Cached {
    key: String,
    texture: Option<gdk::Texture>,
    hash: Option<[u8; 32]>,
    path: Option<PathBuf>,
    track_prefix: Option<String>,
    generation: u64,
    order: u64,
}
const VIS_SEQ_START: u64 = 1u64 << 48;
pub struct ArtCache {
    textures: HashMap<String, Cached>,
    /// LRU order -> cache key. Warm entries start at 0, visible entries at VIS_SEQ_START
    /// so background-warmed covers always evict before visible ones.
    lru: BTreeMap<u64, String>,
    warm_seq: u64,
    vis_seq: u64,
    /// "{path}:{modified}" -> latest cached key with a texture for O(1) hero seeding.
    by_track: HashMap<String, String>,
    /// Content hash -> (shared texture, reference count, byte size).
    shared: HashMap<[u8; 32], (gdk::Texture, usize, usize)>,
    bytes: usize,
    waiting: Vec<(glib::WeakRef<gtk::Picture>, String)>,
    queued: VecDeque<Job>,
    warming: VecDeque<Job>,
    generation: u64,
    inflight: HashSet<String>,
    worker_queue: Arc<(Mutex<JobQueue>, Condvar)>,
    results: mpsc::Receiver<(String, bool, Option<String>, Option<Pixels>)>,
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
                        let prefix = match &job.source {
                            Source::Track(t, _) => Some(track_prefix(t)),
                            Source::File(_) => None,
                        };
                        let result = decode_thumb(&job);
                        if tx.send((job.key, job.warm, prefix, result)).is_err() {
                            break;
                        }
                        crate::wake::rearm();
                    }
                })
                .ok();
        }
        Self {
            textures: HashMap::new(),
            lru: BTreeMap::new(),
            warm_seq: 0,
            vis_seq: VIS_SEQ_START,
            by_track: HashMap::new(),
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
        for (_, (tex, _, _)) in self.shared.drain() {
            crate::scene::unregister_backdrop(&tex);
        }
        let (mutex, cvar) = &*self.worker_queue;
        if let Ok(mut q) = mutex.lock() {
            q.closed = true;
            q.visible.clear();
            q.warming.clear();
            cvar.notify_all();
        }
    }
}
fn track_prefix(track: &Track) -> String {
    format!("{}:{}", track.path.display(), track.modified)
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
        if let Some(tex) = self
            .textures
            .get(&thumb_key)
            .and_then(|t| t.texture.clone())
        {
            return Some(tex);
        }
        let prefix = track_prefix(track);
        self.by_track
            .get(&prefix)
            .and_then(|k| self.textures.get(k))
            .and_then(|t| t.texture.clone())
    }
    fn request_job(&mut self, picture: &gtk::Picture, job: Job) {
        // Keep the shown image until the new one is ready: no blank flash, and the
        // cover crossfade has an outgoing image to fade from.
        self.waiting
            .retain(|(w, _)| w.upgrade().is_some_and(|p| p != *picture));
        if let Some(item) = self.textures.get_mut(&job.key) {
            let old_order = item.order;
            self.vis_seq = self.vis_seq.wrapping_add(1).max(VIS_SEQ_START);
            item.order = self.vis_seq;
            picture.set_paintable(item.texture.as_ref());
            let new_order = item.order;
            self.lru.remove(&old_order);
            self.lru.insert(new_order, job.key);
            return;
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
        if !self.textures.contains_key(&key) {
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
            .and_then(|k| self.textures.get(k))
            .and_then(|c| c.path.clone())
    }
    fn release_hash(&mut self, hash: Option<[u8; 32]>) {
        if let Some(h) = hash {
            let mut drop_tex = None;
            if let Some((tex, count, size_bytes)) = self.shared.get_mut(&h) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.bytes = self.bytes.saturating_sub(*size_bytes);
                    drop_tex = Some(tex.clone());
                }
            }
            if let Some(tex) = drop_tex {
                crate::scene::unregister_backdrop(&tex);
                self.shared.remove(&h);
            }
        }
    }
    pub fn poll(&mut self) {
        while let Ok((key, warm, prefix, pixels)) = self.results.try_recv() {
            self.inflight.remove(&key);
            let mut cached = Cached {
                key,
                texture: None,
                hash: None,
                path: None,
                track_prefix: prefix,
                generation: self.generation,
                order: 0,
            };
            if let Some(p) = pixels {
                let texture = if let Some((existing, count, _)) = self.shared.get_mut(&p.hash) {
                    *count += 1;
                    existing.clone()
                } else {
                    let format = if p.alpha {
                        gdk::MemoryFormat::R8g8b8a8
                    } else {
                        gdk::MemoryFormat::R8g8b8
                    };
                    let tex = gdk::MemoryTexture::new(
                        p.width,
                        p.height,
                        format,
                        &p.bytes,
                        p.stride as usize,
                    )
                    .upcast::<gdk::Texture>();
                    let blur_tex = gdk::MemoryTexture::new(
                        p.blur_width,
                        p.blur_height,
                        gdk::MemoryFormat::R8g8b8a8,
                        &p.blur_bytes,
                        p.blur_width as usize * 4,
                    )
                    .upcast::<gdk::Texture>();
                    crate::scene::register_backdrop(&tex, blur_tex);
                    let size_bytes = (p.width as usize * p.height as usize * 4)
                        + (p.blur_width as usize * p.blur_height as usize * 4);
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
            if cached.texture.is_some() {
                if let Some(ref pfx) = cached.track_prefix {
                    self.by_track.insert(pfx.clone(), cached.key.clone());
                }
            }
            // A revalidated entry keeps its place in the LRU; a new warm entry
            // is the first candidate for eviction, a visible one the last.
            if let Some(old) = self.textures.remove(&cached.key) {
                cached.order = old.order;
                self.release_hash(old.hash);
            } else if warm {
                self.warm_seq = self.warm_seq.wrapping_add(1);
                if self.warm_seq >= VIS_SEQ_START {
                    self.warm_seq = 1;
                }
                cached.order = self.warm_seq;
                self.lru.insert(cached.order, cached.key.clone());
            } else {
                self.vis_seq = self.vis_seq.wrapping_add(1).max(VIS_SEQ_START);
                cached.order = self.vis_seq;
                self.lru.insert(cached.order, cached.key.clone());
            }
            self.textures.insert(cached.key.clone(), cached);
            let mut checked = 0;
            while (self.textures.len() > 4096 || self.bytes > BUDGET) && checked < self.lru.len() {
                let Some((order, old_key)) = self.lru.pop_first() else {
                    break;
                };
                if self.export.as_ref() == Some(&old_key) && self.textures.len() > 1 {
                    self.vis_seq = self.vis_seq.wrapping_add(1).max(VIS_SEQ_START);
                    if let Some(item) = self.textures.get_mut(&old_key) {
                        item.order = self.vis_seq;
                    }
                    self.lru.insert(self.vis_seq, old_key);
                    checked += 1;
                    continue;
                }
                if let Some(old) = self.textures.remove(&old_key) {
                    if old.order != order {
                        self.textures.insert(old_key, old);
                        continue;
                    }
                    if let Some(ref pfx) = old.track_prefix {
                        if self.by_track.get(pfx).map(String::as_str) == Some(&old.key) {
                            self.by_track.remove(pfx);
                        }
                    }
                    self.release_hash(old.hash);
                }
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
            if self.textures.get(&job.key).map(|c| c.generation) == Some(self.generation)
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
/// Downscale to at most 128px and apply 3 separable 7-tap box blur passes off the main thread.
/// Stage draws the resulting tiny texture directly instead of running a GPU Gaussian blur pass per frame.
fn blur_backdrop(pix: &gdk_pixbuf::Pixbuf) -> (glib::Bytes, i32, i32) {
    let (w, h) = (pix.width(), pix.height());
    if w <= 0 || h <= 0 {
        return (glib::Bytes::from_owned(vec![0, 0, 0, 255]), 1, 1);
    }
    let scale = (128.0 / w.max(h) as f64).min(1.0);
    let bw = ((w as f64 * scale).round() as i32).max(1);
    let bh = ((h as f64 * scale).round() as i32).max(1);
    let small = pix
        .scale_simple(bw, bh, gdk_pixbuf::InterpType::Bilinear)
        .unwrap_or_else(|| pix.clone());
    let bw = small.width();
    let bh = small.height();
    let raw = small.read_pixel_bytes();
    let raw = raw.as_ref();
    let stride = small.rowstride() as usize;
    let has_alpha = small.has_alpha();
    let ch = small.n_channels() as usize;
    let len = bw as usize * bh as usize * 4;
    let mut src = vec![0u8; len];
    for y in 0..bh as usize {
        for x in 0..bw as usize {
            let s = y * stride + x * ch;
            let d = (y * bw as usize + x) * 4;
            src[d] = raw.get(s).copied().unwrap_or(0);
            src[d + 1] = raw.get(s + 1).copied().unwrap_or(0);
            src[d + 2] = raw.get(s + 2).copied().unwrap_or(0);
            src[d + 3] = if has_alpha {
                raw.get(s + 3).copied().unwrap_or(255)
            } else {
                255
            };
        }
    }
    let mut tmp = vec![0u8; len];
    let wi = bw as isize;
    let hi = bh as isize;
    const R: isize = 3;
    for _ in 0..3 {
        // Horizontal 7-tap clamp-to-edge pass: src -> tmp.
        for y in 0..hi {
            let row = (y * wi) as usize;
            for x in 0..wi {
                let mut sum = [0u32; 4];
                for k in -R..=R {
                    let sx = (x + k).clamp(0, wi - 1) as usize;
                    let idx = (row + sx) * 4;
                    sum[0] += src[idx] as u32;
                    sum[1] += src[idx + 1] as u32;
                    sum[2] += src[idx + 2] as u32;
                    sum[3] += src[idx + 3] as u32;
                }
                let out = (row + x as usize) * 4;
                tmp[out] = (sum[0] / 7) as u8;
                tmp[out + 1] = (sum[1] / 7) as u8;
                tmp[out + 2] = (sum[2] / 7) as u8;
                tmp[out + 3] = (sum[3] / 7) as u8;
            }
        }
        // Vertical 7-tap clamp-to-edge pass: tmp -> src.
        for y in 0..hi {
            for x in 0..wi {
                let mut sum = [0u32; 4];
                for k in -R..=R {
                    let sy = (y + k).clamp(0, hi - 1) as usize;
                    let idx = (sy * wi as usize + x as usize) * 4;
                    sum[0] += tmp[idx] as u32;
                    sum[1] += tmp[idx + 1] as u32;
                    sum[2] += tmp[idx + 2] as u32;
                    sum[3] += tmp[idx + 3] as u32;
                }
                let out = (y as usize * wi as usize + x as usize) * 4;
                src[out] = (sum[0] / 7) as u8;
                src[out + 1] = (sum[1] / 7) as u8;
                src[out + 2] = (sum[2] / 7) as u8;
                src[out + 3] = (sum[3] / 7) as u8;
            }
        }
    }
    (glib::Bytes::from_owned(src), bw, bh)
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
    let (blur_bytes, blur_width, blur_height) = blur_backdrop(&pix);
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
        blur_bytes,
        blur_width,
        blur_height,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_backdrop_produces_smooth_rgba_for_rgb_and_rgba() {
        for has_alpha in [false, true] {
            let channels = if has_alpha { 4 } else { 3 };
            let (w, h) = (32, 24);
            let stride = w * channels;
            let mut data = vec![0u8; (h * stride) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = (y * stride + x * channels) as usize;
                    if x < w / 2 {
                        data[i] = 220;
                        data[i + 1] = 40;
                        data[i + 2] = 60;
                    } else {
                        data[i] = 30;
                        data[i + 1] = 160;
                        data[i + 2] = 200;
                    }
                    if has_alpha {
                        data[i + 3] = 255;
                    }
                }
            }
            let pix = gdk_pixbuf::Pixbuf::from_bytes(
                &glib::Bytes::from_owned(data),
                gdk_pixbuf::Colorspace::Rgb,
                has_alpha,
                8,
                w,
                h,
                stride,
            );
            let (bytes, bw, bh) = blur_backdrop(&pix);
            assert_eq!((bw, bh), (w, h));
            assert_eq!(bytes.len(), (bw * bh * 4) as usize);
            let raw = bytes.as_ref();
            let mid = ((h / 2) * w + (w / 2)) as usize * 4;
            assert!(raw[mid] > 40 && raw[mid] < 210);
            assert_eq!(raw[mid + 3], 255);
        }
    }
}
