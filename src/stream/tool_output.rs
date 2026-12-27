//! What a tool handed back: its text and its pictures, kept apart (DEV-1910).
//!
//! A `tool_result` is a string, or a list of blocks. Printing the list as JSON
//! filled the conversation with pages of base64, so every block is read here
//! and none is ever shown as its raw data.

use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::sync::Arc;

use base64::Engine as _;

/// A tool's output, ready to show.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolOutput {
    pub text: String,
    pub pictures: Vec<ToolPicture>,
}

/// A picture, or why there isn't one to show.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolPicture {
    Picture(Arc<Picture>),
    /// Said to the reader in place of the picture.
    Unreadable(&'static str),
}

/// An encoded picture whose header has been read, so its size is known before
/// it is decoded.
#[derive(PartialEq)]
pub struct Picture {
    /// Hash of the bytes, taken once: a picture is looked up on every frame.
    id: u64,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    /// The same for the same bytes.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn read(bytes: Vec<u8>) -> Option<Self> {
        let (width, height) = image::ImageReader::new(Cursor::new(&bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        Some(Self {
            id: hasher.finish(),
            bytes,
            width,
            height,
        })
    }
}

impl Hash for Picture {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.id);
    }
}

/// Sizes only: a log line must not carry the data either.
impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Picture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

impl From<String> for ToolOutput {
    fn from(text: String) -> Self {
        Self {
            text,
            pictures: Vec::new(),
        }
    }
}

impl From<&str> for ToolOutput {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl ToolOutput {
    /// Read the `content` of a `tool_result`.
    pub fn read(content: &serde_json::Value) -> Self {
        let blocks = match content {
            serde_json::Value::String(text) => return text.as_str().into(),
            serde_json::Value::Array(blocks) => blocks,
            serde_json::Value::Null => return Self::default(),
            other => return other.to_string().into(),
        };
        let mut lines: Vec<String> = Vec::new();
        let mut pictures = Vec::new();
        for block in blocks {
            let field = |name: &str| block.get(name).and_then(|v| v.as_str());
            match field("type") {
                Some("text") => lines.push(field("text").unwrap_or_default().to_string()),
                Some("image") => pictures.push(read_picture(block)),
                Some("tool_reference") => {
                    lines.push(format!("Tool: {}", field("tool_name").unwrap_or("?")))
                }
                // Named, so nothing goes missing without a word, but never
                // printed: a kind Allele doesn't know may hold data too.
                other => lines.push(format!("[{}, not shown]", other.unwrap_or("unknown"))),
            }
        }
        Self {
            text: lines.join("\n"),
            pictures,
        }
    }
}

pub(super) fn read_picture(block: &serde_json::Value) -> ToolPicture {
    let Some(data) = block.pointer("/source/data").and_then(|v| v.as_str()) else {
        return ToolPicture::Unreadable("Picture not shown: its data is not in the transcript");
    };
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .ok()
        .and_then(Picture::read)
        .map_or(
            ToolPicture::Unreadable("Picture not shown: it could not be read"),
            |picture| ToolPicture::Picture(Arc::new(picture)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A 2 by 1 PNG.
    fn png() -> String {
        let mut bytes = Vec::new();
        image::RgbaImage::new(2, 1)
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .unwrap();
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn image_block(data: &str) -> serde_json::Value {
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}})
    }

    #[test]
    fn a_picture_and_the_text_beside_it_are_kept_apart() {
        let data = png();
        let out = ToolOutput::read(&json!([
            {"type": "text", "text": "Took a screenshot"},
            image_block(&data),
        ]));
        assert_eq!(out.text, "Took a screenshot");
        let [ToolPicture::Picture(picture)] = out.pictures.as_slice() else {
            panic!("expected one picture, got {:?}", out.pictures);
        };
        assert_eq!((picture.width, picture.height), (2, 1));
    }

    #[test]
    fn a_picture_that_cannot_be_read_says_so_and_shows_no_data() {
        let not_a_picture = base64::engine::general_purpose::STANDARD.encode("not a picture");
        for data in ["%%%", not_a_picture.as_str()] {
            let out = ToolOutput::read(&json!([image_block(data)]));
            assert_eq!(out.text, "");
            assert!(matches!(
                out.pictures.as_slice(),
                [ToolPicture::Unreadable(_)]
            ));
            assert!(!format!("{out:?}").contains(data));
        }
    }

    #[test]
    fn a_picture_kept_elsewhere_says_so() {
        let out = ToolOutput::read(
            &json!([{"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}}]),
        );
        assert!(matches!(
            out.pictures.as_slice(),
            [ToolPicture::Unreadable(_)]
        ));
    }

    #[test]
    fn plain_text_is_untouched() {
        assert_eq!(ToolOutput::read(&json!("a\nb")), "a\nb".into());
    }

    #[test]
    fn other_blocks_are_named_and_never_printed() {
        let out = ToolOutput::read(&json!([
            {"type": "tool_reference", "tool_name": "WebSearch"},
            {"type": "document", "source": {"data": "SECRETDATA"}},
        ]));
        assert_eq!(out.text, "Tool: WebSearch\n[document, not shown]");
    }
}
