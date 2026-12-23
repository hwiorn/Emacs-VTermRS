//! Image events for clients of the session server, which may run on another
//! host and only know the screen.

pub use crate::event::ImageUpdate;
use crate::event::{ImagePlace, TermEvent};
use crate::image_storage::ImageSource;
use crate::images::ImageOp;
use crate::osc_interceptor::{ImageDimension, KittyImageAction};

/// Payloads are kept well below what a client accepts as one message.
pub const MAX_PAYLOAD_BYTES: usize = 12 * 1024 * 1024;

impl ImageUpdate {
    fn from_op(op: ImageOp) -> Option<Self> {
        match op {
            ImageOp::Place { .. } => None,
            ImageOp::EraseFrom { line, alt } => Some(Self::ImagesErased { line, alt }),
            ImageOp::Move { first, last, by, alt } => Some(Self::ImagesMoved { first, last, by, alt }),
            ImageOp::Reflow(moves) => Some(Self::ImagesReflowed { moves }),
        }
    }

    /// The update for EVENT, if that is about an image.
    fn from_event(event: &TermEvent, place: Option<ImagePlace>) -> Option<Self> {
        let update = match event {
            TermEvent::InlineImage(img) => {
                let (source_type, source_data) = payload(img.source.as_ref(), &img.data);
                Self::InlineImage {
                    place,
                    name: img.name.clone().unwrap_or_default(),
                    source_type,
                    source_data,
                    width: dimension(img.width.as_ref()),
                    height: dimension(img.height.as_ref()),
                    preserve_aspect_ratio: img.preserve_aspect_ratio,
                }
            }
            TermEvent::SixelImage(img) => Self::SixelImage {
                place,
                width: img.width,
                height: img.height,
                data: crate::sixel_payload(img).filter(|data| data.len() <= MAX_PAYLOAD_BYTES),
            },
            TermEvent::KittyImage(img) => {
                let (format, source_type, source_data) = crate::prepare_kitty_image_payload(img)
                    .map(|(format, kind, data)| {
                        let (kind, data) = limited(kind, data);
                        (format, kind, data)
                    })
                    .unwrap_or_else(|| {
                        let (kind, data) = payload(img.source.as_ref(), &img.data);
                        (format!("{:?}", img.format), kind, data)
                    });
                let (columns, rows) = img.display_cells();
                Self::KittyImage {
                    place,
                    action: crate::kitty_action_name(img),
                    format,
                    source_type,
                    source_data,
                    width: img.width.unwrap_or(0),
                    height: img.height.unwrap_or(0),
                    id: img.image_id.unwrap_or(0),
                    columns,
                    rows,
                }
            }
            _ => return None,
        };
        // What the program left for the terminal was read.
        event.cleanup_owned_temp_file();
        Some(update)
    }

    pub fn payload_bytes(&self) -> usize {
        match self {
            Self::InlineImage { source_data, .. } | Self::KittyImage { source_data, .. } => {
                source_data.len()
            }
            Self::SixelImage { data, .. } => data.as_ref().map_or(0, String::len),
            _ => 0,
        }
    }
}

/// Replace the image events in EVENTS by updates, among those for OPS, which
/// happened at the same time.
pub(crate) fn image_updates(events: Vec<TermEvent>, ops: Vec<ImageOp>) -> Vec<TermEvent> {
    let update = |update| TermEvent::ImageUpdate(Box::new(update));
    let mut ops = ops.into_iter();
    let mut out = Vec::with_capacity(events.len());
    for event in events {
        let is_shown = match &event {
            TermEvent::InlineImage(_) | TermEvent::SixelImage(_) => true,
            TermEvent::KittyImage(img) => matches!(
                img.action,
                KittyImageAction::Display | KittyImageAction::TransmitAndDisplay
            ),
            _ => false,
        };
        let mut place = None;
        while is_shown && place.is_none() {
            match ops.next() {
                Some(ImageOp::Place { line, col, alt }) => place = Some((line, col, alt)),
                Some(op) => out.extend(ImageUpdate::from_op(op).map(update)),
                None => break,
            }
        }
        out.push(match ImageUpdate::from_event(&event, place) {
            Some(image) => update(image),
            None => event,
        });
    }
    out.extend(ops.filter_map(ImageUpdate::from_op).map(update));
    out
}

fn payload(source: Option<&ImageSource>, data: &[u8]) -> (String, String) {
    // Base64 takes four bytes for three.
    const MAX_DATA_BYTES: usize = MAX_PAYLOAD_BYTES / 4 * 3;
    match source {
        Some(ImageSource::Rejected { reason }) => ("rejected".into(), reason.clone()),
        Some(source) => match source.read_data_with_limit(MAX_DATA_BYTES) {
            Ok(data) => ("inline".into(), base64_simd::STANDARD.encode_to_string(&data)),
            Err(error) => ("rejected".into(), error.to_string()),
        },
        None => limited("inline".into(), base64_simd::STANDARD.encode_to_string(data)),
    }
}

fn limited(kind: String, data: String) -> (String, String) {
    if data.len() > MAX_PAYLOAD_BYTES {
        ("rejected".into(), "image is too large for a client".into())
    } else {
        (kind, data)
    }
}

pub(crate) fn dimension(dimension: Option<&ImageDimension>) -> String {
    match dimension {
        Some(ImageDimension::Pixels(n)) => format!("{n}px"),
        Some(ImageDimension::Cells(n)) => n.to_string(),
        Some(ImageDimension::Percent(n)) => format!("{n}%"),
        Some(ImageDimension::Auto) => "auto".into(),
        None => String::new(),
    }
}
