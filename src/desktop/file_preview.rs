//! Display data prepared off the main thread for one selected package file.

use std::{
    io::Cursor,
    path::Path,
    sync::{Arc, LazyLock},
};

use anyhow::{Result, ensure};
use gpui::{RenderImage, SharedString};
use image::{Frame, ImageFormat, ImageReader, Limits, RgbaImage};
use resvg::{tiny_skia, usvg};
use skilldock::library::{Document, PackageContents, PackageFile};

use super::preview::Preview;

const IMAGE_DIMENSION_LIMIT: u32 = 4096;

pub(super) enum FilePreview {
    Markdown(Preview),
    Text(SharedString),
    Image(Arc<RenderImage>),
    ImageError,
    Attachment,
    TooLarge,
}

pub(super) struct LoadedFile {
    pub document: Option<Document>,
    pub preview: FilePreview,
    pub size: u64,
    pub editable: bool,
}

impl LoadedFile {
    pub fn new(path: &Path, file: PackageFile) -> Self {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default();
        let (document, preview) = match file.contents {
            PackageContents::Text(document) => {
                let preview = if extension.eq_ignore_ascii_case("svg") && !file.primary {
                    image_preview(svg(&document.text))
                } else if file.primary
                    || extension.eq_ignore_ascii_case("md")
                    || extension.eq_ignore_ascii_case("markdown")
                {
                    let markdown = if file.primary {
                        document.body()
                    } else {
                        &document.text
                    };
                    FilePreview::Markdown(Preview::new(markdown))
                } else {
                    FilePreview::Text(document.text.clone().into())
                };
                (Some(document), preview)
            }
            PackageContents::Bytes(bytes) => {
                let preview = if image::guess_format(&bytes).is_ok()
                    || ImageFormat::from_extension(extension).is_some()
                {
                    image_preview(raster(&bytes))
                } else {
                    FilePreview::Attachment
                };
                (None, preview)
            }
            PackageContents::TooLarge => (None, FilePreview::TooLarge),
        };
        Self {
            document,
            preview,
            size: file.size,
            editable: file.editable,
        }
    }
}

fn image_preview(result: Result<RgbaImage>) -> FilePreview {
    match result {
        Ok(mut pixels) => {
            for pixel in pixels.pixels_mut() {
                pixel.0.swap(0, 2);
            }
            FilePreview::Image(Arc::new(RenderImage::new([Frame::new(pixels)])))
        }
        Err(_) => FilePreview::ImageError,
    }
}

fn raster(bytes: &[u8]) -> Result<RgbaImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(IMAGE_DIMENSION_LIMIT);
    limits.max_image_height = Some(IMAGE_DIMENSION_LIMIT);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?.into_rgba8())
}

fn svg(source: &str) -> Result<RgbaImage> {
    static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        Arc::new(fonts)
    });
    let options = usvg::Options {
        fontdb: FONTS.clone(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| None),
            resolve_data: Box::new(|_, _, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(source, &options)?;
    let size = tree.size();
    let scale = (IMAGE_DIMENSION_LIMIT as f32 / size.width().max(size.height())).min(1.);
    let width = (size.width() * scale).ceil() as u32;
    let height = (size.height() * scale).ceil() as u32;
    ensure!(width > 0 && height > 0, "empty SVG viewport");
    let mut pixmap = tiny_skia::Pixmap::new(width, height).expect("bounded SVG dimensions");
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let pixel = pixel.demultiply();
            [pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()]
        })
        .collect();
    Ok(RgbaImage::from_raw(width, height, rgba).expect("one RGBA pixel per SVG pixel"))
}
