//! Display data prepared off the main thread for one selected package file.

use std::{
    io::Cursor,
    path::Path,
    sync::{
        Arc, LazyLock,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Result, ensure};
use gpui::{RenderImage, SharedString};
use image::{Frame, ImageFormat, ImageReader, Limits, RgbaImage};
use resvg::{tiny_skia, usvg};
use skilldock::library::{Document, PackageContents, PackageFile};

use super::preview::Preview;

const IMAGE_DIMENSION_LIMIT: u32 = 4096;

pub(super) enum FilePreview {
    Markdown {
        /// Raw YAML front matter, shown on demand.
        frontmatter: Option<SharedString>,
        body: Preview,
    },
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
    pub revision: (u64, Option<blake3::Hash>),
}

impl LoadedFile {
    pub fn new(path: &Path, file: PackageFile) -> Self {
        let revision = file.preview_revision();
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
                    let (frontmatter, body) = document.markdown_parts();
                    FilePreview::Markdown {
                        frontmatter: frontmatter.map(SharedString::new),
                        body: Preview::new(body),
                    }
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
            revision,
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
    let rejected_resource = AtomicBool::new(false);
    let options = usvg::Options {
        fontdb: FONTS.clone(),
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_string: Box::new(|_, _| {
                rejected_resource.store(true, Ordering::Relaxed);
                None
            }),
            resolve_data: Box::new(|_, _, _| {
                rejected_resource.store(true, Ordering::Relaxed);
                None
            }),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(source, &options)?;
    ensure!(
        !rejected_resource.load(Ordering::Relaxed),
        "SVG uses unsupported image resources"
    );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_svg_previews_but_rejected_image_resources_use_the_error_fallback() {
        let vector = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
            <rect width="10" height="10" fill="red"/>
        </svg>"#;
        assert!(svg(vector).is_ok());
        for href in ["data:image/png;base64,iVBORw0KGgo=", "file:///missing.png"] {
            let image = format!(r#"<image width="10" height="10" href="{href}"/>"#);
            let source = vector.replace("</svg>", &format!("{image}</svg>"));
            assert!(matches!(
                image_preview(svg(&source)),
                FilePreview::ImageError
            ));
        }
    }

    fn markdown_file(text: &str, primary: bool) -> PackageFile {
        PackageFile {
            contents: PackageContents::Text(Document {
                text: text.to_owned(),
                revision: blake3::hash(text.as_bytes()),
            }),
            size: text.len() as u64,
            primary,
            editable: true,
        }
    }

    /// Primary and companion Markdown files both keep their YAML for display
    /// while the editor still receives the complete text.
    #[test]
    fn markdown_previews_split_front_matter_for_every_markdown_file() {
        let text = "---\ntitle: Note\ntags:\n  - one\n---\n# Body\n";
        for (path, primary) in [("SKILL.md", true), ("notes.MARKDOWN", false)] {
            let loaded = LoadedFile::new(Path::new(path), markdown_file(text, primary));
            let FilePreview::Markdown { frontmatter, .. } = &loaded.preview else {
                panic!("missing Markdown preview for {path}")
            };
            assert_eq!(
                frontmatter.as_ref().map(SharedString::as_str),
                Some("title: Note\ntags:\n  - one\n"),
                "{path}"
            );
            assert_eq!(loaded.document.expect("document").text, text);
        }
        let loaded = LoadedFile::new(Path::new("notes.md"), markdown_file("# Body\n", false));
        assert!(matches!(
            loaded.preview,
            FilePreview::Markdown {
                frontmatter: None,
                ..
            }
        ));
    }
}
