//! Image events for clients of the session server, which may run on another
//! host and only know the screen.

pub use crate::event::ImageUpdate;
use crate::event::{ImagePlace, TermEvent};
use crate::image_storage::ImageSource;
use crate::images::{ImageOp, KittyArea, ShownImages};
use crate::osc_interceptor::{ImageDimension, KittyImage, KittyImageAction};
use std::io::Read;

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
                    z: img.z_index(),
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
    /// The pixels of the Kitty images that can be shown again, by their id.
    sizes: Vec<(u32, (u32, u32))>,
}

impl ImageStore {
    /// More does not go into one message to a client.
    const MAX_BYTES: usize = 20 * 1024 * 1024;
    /// Clients keep no more Kitty images either.
    const MAX_KITTY_IMAGES: usize = 256;

    fn keep(&mut self, update: &ImageUpdate, still_shown: &ShownImages) {
        self.shown
            .retain(|update| update.place().is_some_and(|place| still_shown.has(place.0)));
        if let ImageUpdate::KittyImage { action, id, placement, .. } = update {
            if action == "Delete" || (action == "DeletePlacements" && *placement == 0) {
                self.placeholders.retain(|(other, _)| *id != 0 && other != id);
            }
            if action == "Delete" {
                self.kitty.retain(|(other, _)| *id != 0 && other != id);
                self.sizes.retain(|(other, _)| *id != 0 && other != id);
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
            if virtual_place && *id != 0 {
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

    /// Drop stored shown-image payloads that are no longer tracked in STILL_SHOWN.
    pub(crate) fn prune(&mut self, still_shown: &ShownImages) {
        self.shown
            .retain(|update| update.place().is_some_and(|place| still_shown.has(place.0)));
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
    let sizes = &mut store.sizes;
    let events: Vec<_> = events
        .into_iter()
        .map(|event| {
            let area = match &event {
                TermEvent::KittyImage(img) => kitty_area(img, sizes),
                _ => None,
            };
            (event, area)
        })
        .collect();
    let events = events
        .into_iter()
        .map(|(event, area)| {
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
                    (!img.placeholder
                        && matches!(
                            img.action,
                            KittyImageAction::Display | KittyImageAction::TransmitAndDisplay
                        ))
                    .then_some((key, img.given_id))
                }
                _ => None,
            };
            let place = kitty.and_then(|(kitty, given)| {
                ops.by_ref().find_map(|op| {
                    if let ImageOp::Place { line, col, alt } = op {
                        return Some(shown.place(line, col, alt, kitty, given, area));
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

/// The cells that IMG covers if it is shown, for cells of 8 by 16 pixels as programs are
/// told. SIZES are the pixels of the images that can be shown again, by id.
fn kitty_area(img: &KittyImage, sizes: &mut Vec<(u32, (u32, u32))>) -> Option<KittyArea> {
    /// More than any screen has, and few enough to multiply with any size in pixels.
    const MAX_CELLS: u32 = 4096;
    let id = img.image_id.filter(|&id| id > 0);
    let transmitted =
        matches!(img.action, KittyImageAction::Transmit | KittyImageAction::TransmitAndDisplay);
    let pixels = if transmitted {
        let pixels = pixel_size(img);
        sizes.retain(|(other, _)| Some(*other) != id);
        if let (Some(id), Some(pixels)) = (id, pixels) {
            if sizes.len() >= ImageStore::MAX_KITTY_IMAGES {
                sizes.remove(0);
            }
            sizes.push((id, pixels));
        }
        pixels
    } else {
        sizes.iter().find(|(other, _)| Some(*other) == id).map(|&(_, pixels)| pixels)
    };
    if img.placeholder
        || !matches!(img.action, KittyImageAction::Display | KittyImageAction::TransmitAndDisplay)
    {
        return None;
    }
    let [x, y, w, h] = img.source_area().unwrap_or_default();
    let part = |size: u32, start: u32, length: u32| {
        let left = u64::from(size.saturating_sub(start).max(1));
        if length > 0 { left.min(length.into()) } else { left }
    };
    // Without a size, count the one cell that is certain.
    let (w, h) = pixels.map_or((8, 16), |(width, height)| (part(width, x, w), part(height, y, h)));
    let (columns, rows) = img.display_cells();
    let (columns, rows) = match (u64::from(columns.min(MAX_CELLS)), u64::from(rows.min(MAX_CELLS))) {
        (0, 0) => (w.div_ceil(8), h.div_ceil(16)),
        (columns, 0) => (columns, (h * columns * 8).div_ceil(w * 16)),
        (0, rows) => ((w * rows * 16).div_ceil(h * 8), rows),
        both => both,
    };
    let cells = |n: u64| n.clamp(1, MAX_CELLS.into()) as u32;
    Some(KittyArea { columns: cells(columns), rows: cells(rows), z: img.z_index() })
}

/// The pixels of the image that comes with IMG, from its keys or the head of a PNG.
fn pixel_size(img: &KittyImage) -> Option<(u32, u32)> {
    let size = if let (Some(width), Some(height)) = (img.width, img.height) {
        (width, height)
    } else {
        let mut head = [0; 24];
        match img.source.as_ref() {
            Some(ImageSource::TempFile(path) | ImageSource::LocalFile(path)) => {
                std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut head)).ok()?
            }
            Some(ImageSource::Inline(data)) => head.copy_from_slice(data.get(..24)?),
            _ => head.copy_from_slice(img.data.get(..24)?),
        }
        if !head.starts_with(b"\x89PNG\r\n\x1a\n") {
            return None;
        }
        let number = |start: usize| {
            head[start..start + 4].iter().fold(0, |n, &byte| n << 8 | u32::from(byte))
        };
        (number(16), number(20))
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc_interceptor::{
        KittyCompression, KittyImageAction, KittyImageFormat, KittyTransmission,
    };

    fn virtual_kitty_event(action: KittyImageAction, id: u32) -> TermEvent {
        TermEvent::KittyImage(KittyImage {
            action,
            image_id: Some(id),
            image_number: None,
            placement_id: Some(1),
            format: KittyImageFormat::Png,
            transmission: KittyTransmission::Direct,
            compression: KittyCompression::None,
            width: None,
            height: None,
            x_offset: None,
            y_offset: None,
            data: b"abc".to_vec(),
            more_data: false,
            source: Some(ImageSource::Inline(b"abc".to_vec())),
            shm_size: None,
            shm_offset: None,
            frame_number: Some(8),
            base_frame: Some(16),
            frame_gap: None,
            background_color: None,
            compose_mode: None,
            anim_state: None,
            loop_count: None,
            src_frame: None,
            dst_frame: None,
            compose_width: None,
            compose_height: None,
            src_x: None,
            src_y: None,
            dst_x: None,
            dst_y: None,
            free_data: true,
            placeholder: true,
            quiet: 2,
            given_id: false,
        })
    }

    #[test]
    fn image_updates_virtual_placement_does_not_steal_place_op() {
        let mut shown = ShownImages::default();
        let mut store = ImageStore::default();
        let real_display = TermEvent::KittyImage(KittyImage {
            placeholder: false,
            ..match virtual_kitty_event(KittyImageAction::Display, 7) {
                TermEvent::KittyImage(img) => img,
                _ => unreachable!(),
            }
        });
        let events = vec![
            virtual_kitty_event(KittyImageAction::TransmitAndDisplay, 42),
            real_display,
        ];
        let ops = vec![ImageOp::Place {
            line: 5,
            col: 2,
            alt: false,
        }];
        let out = image_updates(events, ops, &mut shown, &mut store);
        assert_eq!(out.len(), 2);
        match &out[0] {
            TermEvent::ImageUpdate(u) => match u.as_ref() {
                ImageUpdate::KittyImage { action, place, .. } => {
                    assert_eq!(action, "TransmitVirtual");
                    assert_eq!(*place, None, "TransmitVirtual must not steal ImageOp::Place");
                }
                other => panic!("unexpected update: {other:?}"),
            },
            other => panic!("unexpected event: {other:?}"),
        }
        match &out[1] {
            TermEvent::ImageUpdate(u) => match u.as_ref() {
                ImageUpdate::KittyImage { action, place, .. } => {
                    assert_eq!(action, "Display");
                    assert!(place.is_some(), "real Display must receive ImageOp::Place");
                }
                other => panic!("unexpected update: {other:?}"),
            },
            other => panic!("unexpected event: {other:?}"),
        }
        assert_eq!(store.shown.len(), 1, "virtual placement must not enter store.shown");
        assert_eq!(store.placeholders.len(), 1, "virtual placement must enter store.placeholders");
    }

    #[test]
    fn image_store_prunes_sizes_and_guards_anonymous_placeholders() {
        let mut shown = ShownImages::default();
        let mut store = ImageStore::default();
        // Anonymous id=0 virtual placement must not be stored in placeholders.
        let _ = image_updates(
            vec![virtual_kitty_event(KittyImageAction::TransmitAndDisplay, 0)],
            vec![],
            &mut shown,
            &mut store,
        );
        assert!(store.placeholders.is_empty());

        // Real virtual placement with id=42 and pixel dimensions.
        let mut with_dims = match virtual_kitty_event(KittyImageAction::TransmitAndDisplay, 42) {
            TermEvent::KittyImage(img) => img,
            _ => unreachable!(),
        };
        with_dims.width = Some(16);
        with_dims.height = Some(8);
        let _ = image_updates(
            vec![TermEvent::KittyImage(with_dims)],
            vec![],
            &mut shown,
            &mut store,
        );
        assert_eq!(store.sizes, vec![(42, (16, 8))]);
        assert_eq!(store.placeholders.len(), 1);

        // DeletePlacements for a single numbered placement (p=1) keeps the virtual entry.
        let del_one = ImageUpdate::KittyImage {
            place: None,
            action: "DeletePlacements".into(),
            format: "Png".into(),
            source_type: "inline".into(),
            source_data: String::new(),
            width: 0,
            height: 0,
            id: 42,
            columns: 0,
            rows: 0,
            placement: 1,
            source_area: None,
            given_id: false,
            z: 0,
        };
        store.keep(&del_one, &shown);
        assert_eq!(store.placeholders.len(), 1);

        // Delete for id=42 clears placeholders, kitty data, and cached sizes.
        let del_all = ImageUpdate::KittyImage {
            place: None,
            action: "Delete".into(),
            format: "Png".into(),
            source_type: "inline".into(),
            source_data: String::new(),
            width: 0,
            height: 0,
            id: 42,
            columns: 0,
            rows: 0,
            placement: 0,
            source_area: None,
            given_id: false,
            z: 0,
        };
        store.keep(&del_all, &shown);
        assert!(store.placeholders.is_empty());
        assert!(!store.kitty.iter().any(|(other, _)| *other == 42));
        assert!(store.sizes.is_empty());
    }
}
