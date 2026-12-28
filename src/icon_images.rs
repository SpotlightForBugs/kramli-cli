//! Local SVG-to-terminal rendering shared by Bootstrap toolbar icons and Mermaid previews.
//! Work happens on a worker thread; the draw loop only handles encoded image data.

use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
#[cfg(test)]
use std::time::Duration;

use image::DynamicImage;
use ratatui::layout::Rect;
use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use ratatui_image::{Resize, ResizeEncodeRender};

/// Apply an explicit terminal color to the bundled monochrome SVG.
pub(crate) fn render_bootstrap_svg_icon_with_color(
    svg: &[u8],
    color: &str,
) -> std::result::Result<DynamicImage, String> {
    let svg = String::from_utf8(svg.to_vec()).map_err(|error| error.to_string())?;
    let svg = svg.replacen("fill=\"currentColor\"", &format!("fill=\"{color}\""), 1);
    let options = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_str(&svg, &options).map_err(|error| error.to_string())?;
    let size = tree.size();
    let width = size.width().ceil().clamp(1.0, 256.0) as u32;
    let height = size.height().ceil().clamp(1.0, 256.0) as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| "could not allocate SVG raster".to_string())?;
    let transform = resvg::tiny_skia::Transform::from_scale(
        width as f32 / size.width(),
        height as f32 / size.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    image::RgbaImage::from_raw(width, height, pixmap.take())
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| "could not decode SVG raster".to_string())
}

const MAX_IMAGES: usize = 24;
#[cfg(test)]
const QUEUE_WAIT: Duration = Duration::from_millis(20);

struct Request {
    key: String,
    area: Rect,
    picker: Picker,
    image: DynamicImage,
    protocol: Option<StatefulProtocol>,
}

struct Result {
    key: String,
    area: Rect,
    result: std::result::Result<StatefulProtocol, String>,
}

pub(crate) struct IconImageRenderer {
    requests: mpsc::Sender<Request>,
    results: mpsc::Receiver<Result>,
    dirty: std::sync::Arc<std::sync::atomic::AtomicBool>,
    images: HashMap<String, StatefulProtocol>,
    encoded_areas: HashMap<String, Rect>,
    pending: HashMap<String, Rect>,
    recent: VecDeque<String>,
}

impl Default for IconImageRenderer {
    fn default() -> Self {
        let (request_tx, request_rx) = mpsc::channel::<Request>();
        let (result_tx, result_rx) = mpsc::channel::<Result>();
        let dirty = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_dirty = std::sync::Arc::clone(&dirty);
        std::thread::Builder::new()
            .name("kramli-icon-images".to_string())
            .spawn(move || {
                while let Ok(request) = request_rx.recv() {
                    let Request {
                        key,
                        area,
                        picker,
                        image,
                        protocol,
                    } = request;
                    let mut protocol =
                        protocol.unwrap_or_else(|| picker.new_resize_protocol(image));
                    let resize = Resize::Fit(None);
                    let size = protocol.size_for(resize.clone(), area.into());
                    protocol.resize_encode(&resize, size);
                    let result = protocol
                        .last_encoding_result()
                        .map_or(Ok(()), |result| result.map_err(|error| error.to_string()))
                        .map(|()| protocol);
                    if result_tx.send(Result { key, area, result }).is_err() {
                        break;
                    }
                    worker_dirty.store(true, std::sync::atomic::Ordering::Release);
                }
            })
            .expect("icon image worker should start");
        Self {
            requests: request_tx,
            results: result_rx,
            dirty,
            images: HashMap::new(),
            encoded_areas: HashMap::new(),
            pending: HashMap::new(),
            recent: VecDeque::new(),
        }
    }
}

impl IconImageRenderer {
    fn refresh(&mut self) {
        while let Ok(completed) = self.results.try_recv() {
            if self.pending.remove(&completed.key).is_none() {
                continue;
            }
            match completed.result {
                Ok(protocol) => {
                    self.encoded_areas
                        .insert(completed.key.clone(), completed.area);
                    self.images.insert(completed.key.clone(), protocol);
                    self.remember(completed.key);
                }
                Err(_) => {
                    self.images.remove(&completed.key);
                    self.encoded_areas.remove(&completed.key);
                }
            }
        }
    }

    fn remember(&mut self, key: String) {
        self.recent.retain(|recent| recent != &key);
        self.recent.push_back(key);
        while self.recent.len() > MAX_IMAGES {
            let Some(oldest) = self.recent.pop_front() else {
                break;
            };
            self.images.remove(&oldest);
            self.encoded_areas.remove(&oldest);
        }
    }

    /// Return an encoded image. During the first frame, callers keep their text fallback.
    pub(crate) fn image(
        &mut self,
        key: &str,
        image: DynamicImage,
        picker: &Picker,
        area: Rect,
    ) -> Option<&mut StatefulProtocol> {
        self.refresh();
        if area.width == 0 || area.height == 0 || self.pending.contains_key(key) {
            return None;
        }
        if self.encoded_areas.get(key) == Some(&area) {
            self.remember(key.to_string());
            return self.images.get_mut(key);
        }
        let protocol = self.images.remove(key);
        self.encoded_areas.remove(key);
        self.requests
            .send(Request {
                key: key.to_string(),
                area,
                picker: picker.clone(),
                image,
                protocol,
            })
            .ok()?;
        self.pending.insert(key.to_string(), area);
        self.remember(key.to_string());
        None
    }

    pub(crate) fn needs_redraw(&mut self) -> bool {
        self.dirty.swap(false, std::sync::atomic::Ordering::AcqRel) || !self.pending.is_empty()
    }

    #[cfg(test)]
    fn wait_for_idle(&mut self) {
        while self.needs_redraw() {
            self.refresh();
            std::thread::sleep(QUEUE_WAIT);
        }
    }

    #[cfg(test)]
    pub(crate) fn rendered_count(&mut self) -> usize {
        self.wait_for_idle();
        self.images.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[kramli_test_macros::test]
    fn svg_coloring_reports_invalid_inputs_and_retains_valid_artwork() {
        assert!(render_bootstrap_svg_icon_with_color(&[0xff], "#fff").is_err());
        assert!(render_bootstrap_svg_icon_with_color(b"not svg", "#fff").is_err());
        let svg = crate::bundled_icons::bootstrap_svg("type-bold").expect("bundled icon");
        let image = render_bootstrap_svg_icon_with_color(svg, "#ffffff").expect("valid SVG");
        assert!(image.width() > 0 && image.height() > 0);
        let oversized =
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="300"></svg>"#;
        assert!(render_bootstrap_svg_icon_with_color(oversized, "#fff").is_ok());
    }

    #[kramli_test_macros::test]
    fn image_renderer_reuses_and_reencodes_only_changed_areas() {
        let picker = Picker::halfblocks();
        let image = crate::bundled_icons::svg_image("type-bold", "#ffffff").unwrap();
        let area = Rect::new(0, 0, 4, 1);
        let mut renderer = IconImageRenderer::default();
        assert!(renderer
            .image("icon", image.clone(), &picker, area)
            .is_none());
        assert!(renderer
            .image("icon", image.clone(), &picker, Rect::new(0, 0, 0, 0))
            .is_none());
        assert!(renderer
            .image("icon", image.clone(), &picker, area)
            .is_none());
        assert!(renderer.rendered_count() == 1);
        assert!(renderer
            .image("icon", image.clone(), &picker, area)
            .is_some());
        assert!(renderer
            .image("icon", image.clone(), &picker, Rect::new(0, 0, 5, 2))
            .is_none());
        assert!(renderer.rendered_count() == 1);
        for index in 0..(MAX_IMAGES + 2) {
            let key = format!("icon-{index}");
            let _ = renderer.image(&key, image.clone(), &picker, area);
        }
        renderer.wait_for_idle();
        assert!(renderer.images.len() <= MAX_IMAGES);
        renderer.pending.clear();
        renderer.refresh();
        renderer.recent.clear();
        assert!(!renderer.needs_redraw());
        assert_eq!(renderer.rendered_count(), renderer.images.len());
    }

    #[kramli_test_macros::test]
    fn image_renderer_clears_stale_images_and_handles_worker_shutdown() {
        let area = Rect::new(0, 0, 4, 1);
        let image = DynamicImage::new_rgba8(2, 2);
        let mut renderer = IconImageRenderer::default();
        let protocol = Picker::halfblocks().new_resize_protocol(image.clone());
        renderer.images.insert("icon".into(), protocol);
        renderer.encoded_areas.insert("icon".into(), area);
        let (_sender, receiver) = mpsc::channel();
        renderer.results = receiver;
        renderer.pending.insert("icon".into(), area);
        _sender
            .send(Result {
                key: "icon".into(),
                area,
                result: Err("encoding failed".into()),
            })
            .unwrap();
        renderer.refresh();
        assert!(renderer.images.is_empty());
        assert!(renderer.encoded_areas.is_empty());
        assert!(renderer.pending.is_empty());

        renderer.pending.clear();
        renderer.refresh();
        drop(_sender);
        renderer.refresh();
        let (_request_sender, request_receiver) = mpsc::channel();
        renderer.requests = _request_sender;
        drop(request_receiver);
        assert!(renderer
            .image("unavailable", image, &Picker::halfblocks(), area)
            .is_none());
        assert!(!renderer.pending.contains_key("unavailable"));
    }

    #[kramli_test_macros::test]
    fn bundled_svg_is_encoded_for_the_toolbar_area() {
        let picker = Picker::halfblocks();
        let image = crate::bundled_icons::svg_image("type-bold", "#ffffff")
            .expect("bundled SVG should rasterize");
        assert!(image.width() > 0);
        let mut renderer = IconImageRenderer::default();
        let area = Rect::new(0, 0, 4, 1);
        assert!(renderer.image("type-bold", image, &picker, area).is_none());
        assert_eq!(renderer.rendered_count(), 1);
    }
}
