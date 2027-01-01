//! What Windows says it does to a stream on its way (Windows 11 only). A
//! driver has to declare its effects itself, so an empty list proves nothing.
use super::*;
use crate::deck::check::{Effect, EffectKind};
use std::sync::Mutex;

/// Where [`super::open`] and the voice's stream leave what they found.
pub(in crate::deck) type Found = Arc<Mutex<Vec<Effect>>>;

/// The identifiers differ in the first number only.
fn known(id: GUID) -> (&'static str, EffectKind) {
    use EffectKind::*;
    if (id.data2, id.data3, id.data4) != (0x8211, 0x11e2, [0x8c, 0x70, 0x2c, 0x27, 0xd7, 0xf0, 0x01, 0xfa]) { return ("other", Tone); }
    match id.data1.wrapping_sub(0x6f64_adbe) {
        0 => ("echo cancellation", Noise),
        1 => ("noise suppression", Noise),
        2 => ("automatic gain", Tone),
        3 => ("beam forming", Noise),
        4 => ("constant tone removal", Noise),
        5 => ("equalizer", Tone),
        6 => ("loudness equalizer", Tone),
        7 => ("bass boost", Tone),
        8 => ("virtual surround", Space),
        9 => ("virtual headphones", Space),
        10 => ("speaker fill", Space),
        11 => ("room correction", Space),
        12 => ("bass management", Tone),
        13 => ("environmental effects", Space),
        14 => ("speaker protection", Tone),
        15 => ("speaker compensation", Tone),
        16 => ("dynamic range compression", Tone),
        17 => ("far field beam forming", Noise),
        18 => ("deep noise suppression", Noise),
        _ => ("other", Tone),
    }
}

/// Of a client that has been initialized. Changes nothing.
pub(super) fn list(client: &IAudioClient) -> Vec<Effect> {
    let Ok(manager) = (unsafe { client.GetService::<IAudioEffectsManager>() }) else { return Vec::new() };
    let (mut first, mut count) = (ptr::null_mut::<AUDIO_EFFECT>(), 0u32);
    if unsafe { manager.GetAudioEffects(&mut first, &mut count) }.is_err() || first.is_null() { return Vec::new(); }
    // SAFETY: `count` entries, allocated for the caller.
    let found = unsafe { std::slice::from_raw_parts(first, count.min(64) as usize) }.iter().map(|e| {
        let (name, kind) = known(e.id);
        Effect { name, kind, on: e.state == AUDIO_EFFECT_STATE_ON }
    }).collect();
    unsafe { CoTaskMemFree(Some(first.cast())) };
    found
}

pub(super) fn note(client: &IAudioClient, found: Option<&Found>) {
    if let Some(found) = found { *found.lock().unwrap_or_else(|e| e.into_inner()) = list(client); }
}

#[test]
fn effects_are_told_apart_by_the_first_number_of_their_identifier() {
    let id = |n: u32| GUID { data1: n, data2: 0x8211, data3: 0x11e2, data4: [0x8c, 0x70, 0x2c, 0x27, 0xd7, 0xf0, 0x01, 0xfa] };
    assert_eq!(known(id(0x6f64adbf)), ("noise suppression", EffectKind::Noise));
    assert_eq!(known(id(0x6f64adc7)), ("virtual headphones", EffectKind::Space));
    assert_eq!(known(id(0x6f64add0)), ("deep noise suppression", EffectKind::Noise));
    assert_eq!(known(GUID::from_u128(1)).0, "other");
}
