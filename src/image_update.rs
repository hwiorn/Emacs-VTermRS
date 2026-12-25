//! Image events for clients of the session server, which may run on another
//! host and only know the screen.

pub use crate::event::ImageUpdate;
use crate::event::{ImagePlace, TermEvent};
use crate::image_storage::ImageSource;
use crate::images::{ImageOp, ShownImages};
use crate::osc_interceptor::{ImageDimension, KittyImageAction};

/// Payloads are kept well below what a client accepts as one message.
pub const MAX_PAYLOAD_BYTES: usize = 12 * 1024 * 1024;

impl ImageUpdate {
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
                    placement: img.placement_id.unwrap_or(0),
                    source_area: img.source_area(),
                    given_id: img.given_id,
                }
            }
            _ => return None,
        };
        // What the program left for the terminal was read.
        event.cleanup_owned_temp_file();
        Some(update)
    }

    fn place(&self) -> Option<ImagePlace> {
        match self {
            Self::InlineImage { place, .. }
            | Self::SixelImage { place, .. }
            | Self::KittyImage { place, .. } => *place,
        }
    }

    fn at(&self, new_place: ImagePlace) -> Self {
        let mut update = self.clone();
        match &mut update {
            Self::InlineImage { place, .. }
            | Self::SixelImage { place, .. }
            | Self::KittyImage { place, .. } => *place = Some(new_place),
        }
        update
    }

    fn is_rejected(&self) -> bool {
        match self {
            Self::InlineImage { source_type, .. } | Self::KittyImage { source_type, .. } => {
                source_type == "rejected"
            }
            Self::SixelImage { data, .. } => data.is_none(),
        }
    }

    pub fn payload_bytes(&self) -> usize {
        match self {
            Self::InlineImage { source_data, .. } | Self::KittyImage { source_data, .. } => {
                source_data.len()
            }
            Self::SixelImage { data, .. } => data.as_ref().map_or(0, String::len),
        }
    }

    /// Replace the data by the reason why it is not sent.
    pub fn reject(&mut self, reason: &str) {
        match self {
            Self::InlineImage { source_type, source_data, .. }
            | Self::KittyImage { source_type, source_data, .. } => {
                *source_type = "rejected".into();
                *source_data = reason.into();
            }
            Self::SixelImage { place, .. } => {
                *self = Self::InlineImage {
                    place: *place,
                    name: "sixel".into(),
                    source_type: "rejected".into(),
                    source_data: reason.into(),
                    width: String::new(),
                    height: String::new(),
                    preserve_aspect_ratio: true,
                }
            }
        }
    }
}

/// The images that are shown and the Kitty images that can be, for clients that
/// attach later.
#[derive(Default)]
pub struct ImageStore {
    /// Data without a place, by the id of the image, oldest first.
    kitty: Vec<(u32, ImageUpdate)>,
    /// What shows each image, oldest first.
    shown: Vec<ImageUpdate>,
    /// The size of images that show where placeholders are, by their id.
    placeholders: Vec<(u32, ImageUpdate)>,
}

impl ImageStore {
    /// More does not go into one message to a client.
    const MAX_BYTES: usize = 20 * 1024 * 1024;
    /// Clients keep no more Kitty images either.
    const MAX_KITTY_IMAGES: usize = 256;

    fn keep(&mut self, update: &ImageUpdate, still_shown: &ShownImages) {
        self.shown
            .retain(|update| update.place().is_some_and(|place| still_shown.has(place.0)));
        if let ImageUpdate::KittyImage { action, id, .. } = update {
            if action == "Delete" || action == "DeletePlacements" {
                self.placeholders.retain(|(other, _)| *id != 0 && other != id);
            }
            if action == "Delete" {
                self.kitty.retain(|(other, _)| *id != 0 && other != id);
                return;
            }
        }
        if update.is_rejected() {
            return;
        }
        let mut show = update.clone();
        if let ImageUpdate::KittyImage { action, id, source_data, .. } = &mut show {
            let virtual_place = action == "TransmitVirtual" || action == "Virtual";
            let transmits = action == "Transmit"
                || action == "TransmitVirtual"
                || (action == "TransmitAndDisplay" && *id != 0);
            if transmits {
                let mut data = update.clone();
                if let ImageUpdate::KittyImage { place, action, .. } = &mut data {
                    *place = None;
                    *action = "Transmit".into();
                }
                self.kitty.retain(|(other, _)| other != id);
                self.kitty.push((*id, data));
                *action = if virtual_place { "Virtual" } else { "Display" }.into();
                source_data.clear();
            }
            if virtual_place {
                let id = *id;
                self.placeholders.retain(|(other, _)| *other != id);
                self.placeholders.push((id, show.clone()));
                if self.placeholders.len() > Self::MAX_KITTY_IMAGES {
                    self.placeholders.remove(0);
                }
            }
        }
        if show.place().is_some() {
            self.shown.push(show);
        }
        self.limit();
    }

    /// Give up the oldest, but data that nothing shows first.
    fn limit(&mut self) {
        let shown_bytes = self.shown.iter().map(ImageUpdate::payload_bytes);
        let kitty_bytes = self.kitty.iter().map(|(_, update)| update.payload_bytes());
        let mut bytes: usize = shown_bytes.chain(kitty_bytes).sum();
        while bytes > Self::MAX_BYTES || self.kitty.len() > Self::MAX_KITTY_IMAGES {
            let is_shown = |id: u32| {
                self.shown.iter().chain(self.placeholders.iter().map(|(_, update)| update)).any(|update| {
                    matches!(update, ImageUpdate::KittyImage { id: shown, .. } if *shown == id)
                })
            };
            let removed = if let Some(i) = self.kitty.iter().position(|(id, _)| !is_shown(*id)) {
                self.kitty.remove(i).1
            } else if self.kitty.len() > Self::MAX_KITTY_IMAGES {
                self.kitty.remove(0).1
            } else if let Some(i) = self.shown.iter().position(|update| update.payload_bytes() > 0) {
                self.shown.remove(i)
            } else {
                self.kitty.remove(0).1
            };
            bytes -= removed.payload_bytes();
        }
    }

    /// What a client needs to show the images at PLACES.
    pub(crate) fn updates(&self, places: &[ImagePlace]) -> Vec<ImageUpdate> {
        let data = self.kitty.iter().map(|(_, update)| update.clone());
        let shown = places.iter().filter_map(|&place| {
            let update = self
                .shown
                .iter()
                .find(|update| update.place().is_some_and(|old| old.0 == place.0))?;
            Some(update.at(place))
        });
        let placeholders = self.placeholders.iter().map(|(_, update)| update.clone());
        data.chain(placeholders).chain(shown).collect()
    }
}

/// Replace the image events in EVENTS by updates with the place of each image, and
/// move the images SHOWN as OPS, which happened at the same time, say. STORE keeps
/// what later clients need.
pub(crate) fn image_updates(
    events: Vec<TermEvent>,
    ops: Vec<ImageOp>,
    shown: &mut ShownImages,
    store: &mut ImageStore,
) -> Vec<TermEvent> {
    let mut ops = ops.into_iter();
    let events = events
        .into_iter()
        .map(|event| {
            // The key of an image that is shown, if it is a Kitty image with one.
            let kitty = match &event {
                TermEvent::InlineImage(_) | TermEvent::SixelImage(_) => Some((None, false)),
                TermEvent::KittyImage(img) => {
                    let key = img.key();
                    match img.action {
                        KittyImageAction::Delete => shown.delete(key),
                        // New data for an id replaces its images.
                        KittyImageAction::Transmit | KittyImageAction::TransmitAndDisplay
                            if key.is_some() =>
                        {
                            shown.delete(key.map(|(id, _)| (id, 0)))
                        }
                        _ => {}
                    }
                    matches!(
                        img.action,
                        KittyImageAction::Display | KittyImageAction::TransmitAndDisplay
                    )
                    .then_some((key, img.given_id))
                }
                _ => None,
            };
            let place = kitty.and_then(|(kitty, given)| {
                ops.by_ref().find_map(|op| {
                    if let ImageOp::Place { line, col, alt } = op {
                        return Some(shown.place(line, col, alt, kitty, given));
                    }
                    shown.apply(&op);
                    None
                })
            });
            match ImageUpdate::from_event(&event, place) {
                Some(update) => {
                    store.keep(&update, shown);
                    TermEvent::ImageUpdate(Box::new(update))
                }
                None => event,
            }
        })
        .collect();
    ops.for_each(|op| shown.apply(&op));
    events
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
