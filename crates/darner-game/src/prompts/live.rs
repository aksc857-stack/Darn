//! A live key cap keeps its original position and adds one label track.
//! Its frames carry the player's installed layouts. The movie selects a
//! frame on its own UI thread, without reloading the menu or changing input.

use std::collections::{HashMap, HashSet};

use darner_formats::gfx::{Movie, append_tag, tag_stream};

use super::{Glyph, key_caps_in_layout, live_script};

const END: u16 = 0;
const SHOW_FRAME: u16 = 1;
const PLACE: u16 = 26;
const REMOVE: u16 = 28;
const SHAPE: u16 = 32;
const SPRITE: u16 = 39;
const ABC: u16 = 82;
const LIMIT: usize = 256 << 10;

fn word(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(*data.get(at..)?.first_chunk()?))
}

fn matrix_size(bytes: &[u8]) -> Option<usize> {
    let read = |at: usize, count: usize| {
        (at..at + count).try_fold(0usize, |value, bit| {
            Some((value << 1) | usize::from((bytes.get(bit / 8)? >> (7 - bit % 8)) & 1))
        })
    };
    let mut at = 0;
    for _ in 0..2 {
        // The optional scales and skews each have two signed fields.
        let present = read(at, 1)?;
        at += 1;
        if present != 0 {
            at += 5 + 2 * read(at, 5)?;
        }
    }
    // The two translations follow even when their bit width is zero.
    Some((at + 5 + 2 * read(at, 5)?).div_ceil(8))
}

/// Identifies the label placement of a still icon that uses only the simple
/// matrix-only placements of this icon library.
fn front_of(body: &[u8]) -> Option<u16> {
    let mut layers = Vec::new();
    let frames = word(body, 2)?;
    if frames > 1 {
        return None;
    }
    let mut shown = false;
    for (code, place) in tag_stream(body.get(4..)?)? {
        match code {
            PLACE if !shown && place.first() == Some(&6) && place.len() >= 6 => {
                if matrix_size(&place[5..])? != place.len() - 5 {
                    return None;
                }
                layers.push((word(place, 1)?, word(place, 3)?));
            }
            SHOW_FRAME if frames == 1 && !shown && place.is_empty() => shown = true,
            END if place.is_empty() => {}
            _ => return None,
        }
    }
    layers.sort_unstable();
    if shown != (frames == 1) || layers.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    Some(layers.get(1)?.1)
}

fn named_label(sprite: &[u8], front: u16) -> Option<Vec<u8>> {
    let mut out = sprite.get(..4)?.to_vec();
    let still = word(sprite, 2)? == 0;
    // Scaleform also stores still sprites without a ShowFrame. Give the
    // patched symbol a normal frame so its child has a timeline to live on.
    out[2..4].copy_from_slice(&1u16.to_le_bytes());
    for (code, body) in tag_stream(sprite.get(4..)?)? {
        if code == PLACE && word(body, 3)? == front {
            let mut named = body.to_vec();
            // Only character and matrix were present. The name follows the
            // matrix, so all of the original transform stays byte-for-byte.
            named[0] |= 0x20;
            named.extend_from_slice(live_script::CHILD.as_bytes());
            named.push(0);
            append_tag(&mut out, code, &named)?;
        } else {
            if still && code == END {
                append_tag(&mut out, SHOW_FRAME, &[])?;
            }
            append_tag(&mut out, code, body)?;
        }
    }
    Some(out)
}

fn label_track(
    out: &mut Vec<u8>,
    front: u16,
    layouts: &[HashMap<u16, &[u8]>],
    last: &mut u16,
) -> Option<()> {
    let mut sprite = front.to_le_bytes().to_vec();
    sprite.extend(u16::try_from(layouts.len()).ok()?.to_le_bytes());
    let mut used = HashMap::new();
    let mut before = None;
    for shapes in layouts {
        let shape = *shapes.get(&front)?;
        let id = if let Some(&id) = used.get(shape) {
            id
        } else {
            *last = last.checked_add(1)?;
            let mut shape_body = shape.to_vec();
            shape_body.get_mut(..2)?.copy_from_slice(&last.to_le_bytes());
            append_tag(out, SHAPE, &shape_body)?;
            used.insert(shape, *last);
            *last
        };
        if before != Some(id) {
            if before.is_some() {
                append_tag(&mut sprite, REMOVE, &[1, 0])?;
            }
            let [a, b] = id.to_le_bytes();
            append_tag(&mut sprite, PLACE, &[6, 1, 0, a, b, 0])?;
        }
        append_tag(&mut sprite, SHOW_FRAME, &[])?;
        before = Some(id);
    }
    append_tag(&mut sprite, END, &[])?;
    append_tag(out, SPRITE, &sprite)
}

/// All non-label artwork comes from the normal redrawn movie. In particular,
/// unsupported or animated controls still take the same fallback as before.
pub(super) fn redraw(
    original: &[u8],
    layouts: &[[char; 26]],
    glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Option<Vec<u8>> {
    if layouts.len() < 2 {
        return None;
    }
    let icons = super::read_icons(original).ok()?;
    let permitted: HashSet<_> = icons.icons.iter().filter_map(|(_, shapes)| shapes.get(1).copied()).collect();
    let pictures: Vec<_> = layouts.iter()
        .map(|letters| key_caps_in_layout(original, glyph, Some(letters)).ok())
        .collect::<Option<_>>()?;
    let movies: Vec<_> = pictures.iter().map(|painted| Movie::parse(painted)).collect::<Option<_>>()?;
    let variants: Vec<HashMap<_, _>> = movies.iter().map(|movie| {
        movie.tag_bodies().filter(|(code, _)| *code == SHAPE)
            .map(|(_, body)| Some((word(body, 0)?, body))).collect()
    }).collect::<Option<_>>()?;
    let base = movies.first()?;
    let classes = base.classes()?;
    let root = classes.iter().find_map(|&(id, name)| (id == 0).then_some(name))?;
    let mut last = classes.iter().map(|(id, _)| *id).max()?;
    let mut sprites = HashMap::new();
    let mut fronts = HashSet::new();
    let mut names = Vec::new();
    let mut scripts = 0;
    for (code, body) in base.tag_bodies() {
        // The live writer only accepts this small, self-contained vector
        // library. A new tag type might introduce more character IDs.
        match code {
            SHAPE | SPRITE => last = last.max(word(body, 0)?),
            ABC => scripts += 1,
            END | SHOW_FRAME | 9 | 43 | 56 | 69 | 76 | 1000 => {}
            _ => return None,
        }
        if code != SPRITE {
            continue;
        }
        let id = word(body, 0)?;
        let Some(front) = front_of(body).filter(|id| permitted.contains(id)) else { continue };
        let first = variants[0].get(&front)?;
        if variants.iter().skip(1).all(|shapes| shapes.get(&front) == Some(first)) {
            continue;
        }
        let name = classes.iter().find_map(|&(which, name)| (id == which).then_some(name))?;
        sprites.insert(id, front);
        fronts.insert(front);
        names.push(name);
    }
    if names.is_empty() || scripts != 1 {
        return None;
    }
    let result = base.rewrite_tags(|out, code, body| match code {
        SHAPE if fronts.contains(&word(body, 0)?) => label_track(out, word(body, 0)?, &variants, &mut last),
        SPRITE => {
            if let Some(&front) = sprites.get(&word(body, 0)?) {
                append_tag(out, code, &named_label(body, front)?)
            } else {
                append_tag(out, code, body)
            }
        }
        ABC => append_tag(out, code, &live_script::attach(body, root, &names)?),
        _ => append_tag(out, code, body),
    })?;
    (result.len() <= LIMIT).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn still_sprite(frames: u16) -> Vec<u8> {
        let mut body = 42u16.to_le_bytes().to_vec();
        body.extend(frames.to_le_bytes());
        append_tag(&mut body, PLACE, &[6, 2, 0, 19, 0, 0]).unwrap();
        append_tag(&mut body, PLACE, &[6, 1, 0, 11, 0, 0]).unwrap();
        for _ in 0..frames {
            append_tag(&mut body, SHOW_FRAME, &[]).unwrap();
        }
        append_tag(&mut body, END, &[]).unwrap();
        body
    }

    #[test]
    fn a_static_symbol_and_a_one_frame_symbol_get_the_same_named_label() {
        let still = still_sprite(0);
        let one = still_sprite(1);
        assert_eq!(front_of(&still), Some(19));
        assert_eq!(front_of(&one), Some(19));
        assert_eq!(front_of(&still_sprite(2)), None);
        let named = named_label(&still, 19).unwrap();
        assert_eq!(named, named_label(&one, 19).unwrap());
        assert_eq!(word(&named, 2), Some(1));
        let tags: Vec<_> = tag_stream(&named[4..]).unwrap().collect();
        assert_eq!(tags[0].1[0], 0x26);
        assert_eq!(&tags[0].1[1..6], &[2, 0, 19, 0, 0]);
        assert_eq!(&tags[0].1[6..tags[0].1.len() - 1], live_script::CHILD.as_bytes());
        assert_eq!(tags[1].1, &[6, 1, 0, 11, 0, 0]);
        assert_eq!((tags[2].0, tags[3].0), (SHOW_FRAME, END));
    }

    #[test]
    fn a_placement_with_a_truncated_matrix_cannot_be_named() {
        let mut sprite = still_sprite(0);
        sprite[11] = 0x80; // announces scale fields beyond this one-byte matrix
        assert_eq!(front_of(&sprite), None);
    }

    #[test]
    fn different_frames_share_a_shape_if_their_labels_match() {
        let latin: &[u8] = &[19, 0, 0x11];
        let cyrillic: &[u8] = &[19, 0, 0x22];
        let layouts = [latin, cyrillic, cyrillic, latin].map(|shape| HashMap::from([(19, shape)]));
        let mut out = Vec::new();
        let mut last = 40;
        label_track(&mut out, 19, &layouts, &mut last).unwrap();
        assert_eq!(last, 42);
        append_tag(&mut out, END, &[]).unwrap();
        let tags: Vec<_> = tag_stream(&out).unwrap().collect();
        assert_eq!(tags.iter().map(|(code, _)| *code).collect::<Vec<_>>(), [SHAPE, SHAPE, SPRITE, END]);
        assert_eq!(tags[0].1, &[41, 0, 0x11]);
        assert_eq!(tags[1].1, &[42, 0, 0x22]);
        let track = tags[2].1;
        assert_eq!(&track[..4], &[19, 0, 4, 0]);
        let changes: Vec<_> = tag_stream(&track[4..]).unwrap().filter_map(|(code, body)| {
            if code == PLACE { word(body, 3) } else { None }
        }).collect();
        assert_eq!(changes, [41, 42, 41]);
    }
}
