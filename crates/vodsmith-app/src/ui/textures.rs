//! Gallery image textures: decoded on a worker thread, cached by
//! `(path, mtime)`, uploaded a few per frame. `get` never blocks.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::SystemTime;

use egui::{ColorImage, TextureHandle, TextureOptions};
use vodsmith_media::gallery::ImageRef;
use vodsmith_media::logos::{self, LogoImage};

/// Longest side of a decoded image, in pixels (cards are at most ~340 pt).
const MAX_PX: u32 = 640;
/// Textures uploaded per frame, so 50 covers arriving at once do not
/// stall one frame.
const UPLOADS_PER_FRAME: usize = 6;

enum Slot {
    Loading,
    Ready(TextureHandle),
    Failed,
}

struct Entry {
    mtime: Option<SystemTime>,
    slot: Slot,
}

struct Done {
    path: PathBuf,
    mtime: Option<SystemTime>,
    image: Option<LogoImage>,
}

pub struct TextureCache {
    ctx: egui::Context,
    entries: HashMap<PathBuf, Entry>,
    jobs: Sender<(PathBuf, Option<SystemTime>)>,
    done: Receiver<Done>,
    backlog: Vec<Done>,
}

impl TextureCache {
    pub fn new(ctx: &egui::Context) -> TextureCache {
        let (jobs, job_rx) = channel::<(PathBuf, Option<SystemTime>)>();
        let (done_tx, done) = channel::<Done>();
        let repaint = ctx.clone();
        // One worker; it ends when the cache (the job sender) is dropped.
        std::thread::spawn(move || {
            while let Ok((path, mtime)) = job_rx.recv() {
                let image = match logos::load_preview(&path, MAX_PX) {
                    Ok(i) => Some(i),
                    Err(e) => {
                        tracing::warn!("gallery image: {e}");
                        None
                    }
                };
                if done_tx.send(Done { path, mtime, image }).is_err() {
                    break;
                }
                repaint.request_repaint();
            }
        });
        TextureCache {
            ctx: ctx.clone(),
            entries: HashMap::new(),
            jobs,
            done,
            backlog: Vec::new(),
        }
    }

    /// Uploads decoded images (a few per call). Call once per frame.
    pub fn poll(&mut self) {
        self.backlog.extend(self.done.try_iter());
        let n = self.backlog.len().min(UPLOADS_PER_FRAME);
        for d in self.backlog.drain(..n) {
            let Some(e) = self.entries.get_mut(&d.path) else {
                continue;
            };
            // A newer file version was asked for meanwhile: drop this one.
            if e.mtime != d.mtime || !matches!(e.slot, Slot::Loading) {
                continue;
            }
            e.slot = match d.image {
                Some(img) => Slot::Ready(self.ctx.load_texture(
                    d.path.display().to_string(),
                    ColorImage::from_rgba_unmultiplied([img.width, img.height], &img.rgba),
                    TextureOptions::LINEAR,
                )),
                None => Slot::Failed,
            };
        }
        if !self.backlog.is_empty() {
            self.ctx.request_repaint();
        }
    }

    /// The texture for this file version, or `None` while it decodes (or
    /// when it cannot be read). A changed mtime starts a new decode and
    /// drops the old texture.
    pub fn get(&mut self, img: &ImageRef) -> Option<TextureHandle> {
        match self.entries.get(&img.path) {
            Some(e) if e.mtime == img.mtime => {
                return match &e.slot {
                    Slot::Ready(t) => Some(t.clone()),
                    _ => None,
                };
            }
            _ => {}
        }
        self.entries.insert(
            img.path.clone(),
            Entry {
                mtime: img.mtime,
                slot: Slot::Loading,
            },
        );
        let _ = self.jobs.send((img.path.clone(), img.mtime));
        None
    }

    /// Whether this file version is still being decoded.
    pub fn loading(&self, img: &ImageRef) -> bool {
        self.entries
            .get(&img.path)
            .is_some_and(|e| e.mtime == img.mtime && matches!(e.slot, Slot::Loading))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn png(path: &std::path::Path, w: u32, h: u32, age: u64) {
        image::RgbaImage::from_pixel(w, h, image::Rgba([10, 200, 10, 255]))
            .save(path)
            .unwrap();
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    }

    fn wait(c: &mut TextureCache, img: &ImageRef) -> Option<TextureHandle> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            c.poll();
            if let Some(t) = c.get(img) {
                return Some(t);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn decodes_off_thread_and_caches_by_path_and_mtime() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.png");
        png(&p, 64, 32, 100);
        let mut c = TextureCache::new(&egui::Context::default());

        let v1 = ImageRef::of(p.clone());
        assert!(
            c.get(&v1).is_none(),
            "the first call only queues the decode"
        );
        assert!(c.loading(&v1));
        let tex = wait(&mut c, &v1).expect("decoded");
        assert_eq!(tex.size(), [64, 32]);
        // Same version: the same texture, no new decode.
        assert_eq!(c.get(&v1).unwrap().id(), tex.id());

        // The file changes (new mtime): the old texture is not served and
        // the new one is decoded.
        png(&p, 16, 16, 5);
        let v2 = ImageRef::of(p.clone());
        assert_ne!(v1, v2);
        assert!(c.get(&v2).is_none());
        assert!(c.loading(&v2));
        let tex2 = wait(&mut c, &v2).expect("decoded again");
        assert_eq!(tex2.size(), [16, 16]);
        assert_ne!(tex2.id(), tex.id());
    }

    #[test]
    fn unreadable_files_fail_quietly() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("bad.jpg");
        std::fs::write(&p, b"not an image").unwrap();
        let mut c = TextureCache::new(&egui::Context::default());
        let img = ImageRef::of(p);
        assert!(c.get(&img).is_none());
        let end = Instant::now() + Duration::from_secs(10);
        while c.loading(&img) && Instant::now() < end {
            c.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!c.loading(&img));
        assert!(c.get(&img).is_none());
    }
}
