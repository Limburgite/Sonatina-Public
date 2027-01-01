//! What is around the networks, without them: the tests with them go through
//! the phone's interface (`ams-mobile/tests/parts.rs`).

use super::*;

/// Tones up to 10 kHz, different left and right, that start and end softly.
fn tones(frames: usize) -> Vec<f32> {
    let edge = (frames / 4).clamp(1, 4000) as f64;
    (0..frames)
        .flat_map(|i| {
            let t = i as f64 / RATE as f64;
            let soft = |x: f64| 0.5 - 0.5 * (std::f64::consts::PI * (x / edge).min(1.0)).cos();
            let k = soft(i as f64) * soft((frames - 1 - i) as f64);
            let tone = |hz: f64| (std::f64::consts::TAU * hz * t).sin() * k;
            [0.3 * tone(220.0) + 0.1 * tone(3300.0) + 0.05 * tone(9900.0), 0.2 * tone(330.0) - 0.15 * tone(5000.0)]
        })
        .map(|x| x as f32)
        .collect()
}

fn stored(folder: &Path, name: &str, samples: &[f32]) -> Pcm {
    let path = folder.join(name);
    let mut file = PcmWriter::create(&path).unwrap();
    // Pieces of any length.
    samples.chunks(2 * 7919).for_each(|c| file.push(c).unwrap());
    assert_eq!(file.finish().unwrap(), samples.len() / 2);
    Pcm::open(&path).unwrap()
}

fn largest(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).fold(0.0, |m, (a, b)| m.max((a - b).abs()))
}

#[test]
fn the_transforms_alone_give_the_song_back() {
    let folder = tempfile::tempdir().unwrap();
    // Around the borders of the blocks of both: 524 288 and 254 976 frames.
    for frames in [1usize, 300, 50_001, 254_976, 254_977, 255_400, 520_192, 520_193, 700_000, 1_050_000] {
        let x = tones(frames);
        let mut song = stored(folder.path(), "song", &x);
        let mut out = Vec::new();
        let mut shares = Vec::new();
        let loudest = first::Net::without()
            .voice(&mut song, &mut |x| { out.extend_from_slice(x); Ok(()) }, &mut |done| { shares.push(done); Ok(()) })
            .unwrap();
        let first = largest(&x, &out);
        assert!((loudest - x.iter().fold(0.0f32, |m, v| m.max(v.abs()))).abs() < 1e-4);
        assert!(shares.windows(2).all(|w| w[0] < w[1]) && shares.last() == Some(&1.0));
        out.clear();
        let wanted = vec![true; second::blocks(frames)];
        second::Net::without().voice(&mut song, &wanted, &mut |x| { out.extend_from_slice(x); Ok(()) }, &mut |_| Ok(())).unwrap();
        let second = largest(&x, &out);
        println!("{frames} frames: largest error {first:.1e} and {second:.1e}");
        // Half a step of 16 bit is 1.5e-5. A sound of a few samples has
        // parts above what the networks see.
        assert!(frames < 1000 || (first < 5e-5 && second < 5e-5));
    }
}

#[test]
fn a_block_left_out_is_silent_and_joins_without_a_click() {
    let folder = tempfile::tempdir().unwrap();
    let frames = 700_000;
    let x = tones(frames);
    let mut song = stored(folder.path(), "song", &x);
    let mut out = Vec::new();
    let mut calls = 0;
    second::Net::without()
        .voice(&mut song, &[true, false, true], &mut |x| { out.extend_from_slice(x); Ok(()) }, &mut |_| { calls += 1; Ok(()) })
        .unwrap();
    assert_eq!((out.len(), calls), (x.len(), 3));
    let part = |from: usize, to: usize| 2 * from..2 * to;
    assert!(largest(&x[part(0, 254_000)], &out[part(0, 254_000)]) < 5e-5);
    assert!(out[part(255_600, 509_300)].iter().all(|v| *v == 0.0));
    assert!(largest(&x[part(511_000, frames)], &out[part(511_000, frames)]) < 5e-5);
    // Half way through the first join it is half as loud.
    let near = part(254_976 - 20, 254_976 + 20);
    let sum = |x: &[f32]| x.iter().map(|v| v.abs()).sum::<f32>();
    assert!((sum(&out[near.clone()]) / sum(&x[near]) - 0.5).abs() < 0.03);
}

/// A stopped run ends at the next block, with an error that says so.
#[test]
fn stopping() {
    let folder = tempfile::tempdir().unwrap();
    let mut song = stored(folder.path(), "song", &tones(1_600_000));
    let mut meter = Meter { tell: &mut |_, share| share < 0.3, step: Step::Listening, from: 0.0, to: 0.0 };
    meter.begin(Step::Listening, 1.0, 0.0);
    let mut frames = 0;
    let e = first::Net::without().voice(&mut song, &mut |x| { frames += x.len() / 2; Ok(()) }, &mut |done| meter.at(done)).unwrap_err();
    assert!(matches!(e, Error::Invalid(m) if m == "cancelled"));
    assert!(frames > 0 && frames < 1_100_000, "{frames}");
}

#[test]
fn the_share_of_the_work_rises_evenly_and_never_back() {
    let mut seen = Vec::new();
    let mut tell = |_, share| { seen.push(share); true };
    let mut meter = Meter { tell: &mut tell, step: Step::Listening, from: 0.0, to: 0.0 };
    meter.begin(Step::Listening, 1.0, 5.0);
    (0..=10).for_each(|i| meter.at(i as f32 / 10.0).unwrap());
    // Half of the second step turned out not to be needed.
    meter.begin(Step::ListeningAgain, 2.0, 0.5);
    (0..=10).for_each(|i| meter.at(i as f32 / 10.0).unwrap());
    meter.begin(Step::Joining, 0.5, 0.0);
    meter.at(1.0).unwrap();
    assert!((seen[10] - 1.0 / 6.0).abs() < 1e-6 && seen.last() == Some(&1.0));
    assert!(seen.windows(2).all(|w| w[0] <= w[1]));
}

/// Levels of a voice that is so loud (its mean square) for so many seconds.
fn levels(parts: &[(f32, usize)]) -> Vec<f32> {
    parts.iter().flat_map(|(level, secs)| vec![*level; secs * 100]).collect()
}

#[test]
fn a_voice_only_one_network_hears_goes_back_to_the_instruments() {
    // Both hear the singer for four seconds; the second one also takes the
    // guitar after that for a voice, the first one a trace of it.
    let (a, b) = (levels(&[(0.02, 4), (1e-6, 4)]), levels(&[(0.03, 4), (0.02, 4)]));
    let open = gate::agreement(&a, &b);
    assert!(open[..340].iter().all(|g| *g == 1.0) && open[460..].iter().all(|g| *g == 0.0));
    assert!(open.windows(2).all(|w| w[1] <= w[0] + 1e-6 && w[0] - w[1] < 0.1), "it closes softly");
    // Between the middles of the hundredths, and constant beyond them.
    let ramp = [0.0, 1.0];
    assert_eq!((gate::between(&ramp, 0), gate::between(&ramp, 881)), (0.0, 1.0));
    assert!((gate::between(&ramp, 440) - 0.5).abs() < 0.01);
    assert!(gate::agreement(&[], &[]).is_empty());
    // A block is decided by what the gate hears around it: half a second more.
    assert_eq!(gate::reach(second::span(0, 1_000_000), 2268), 0..579 + 50 + 1);
    assert_eq!(gate::reach(second::span(3, 1_000_000), 2268), 1733 - 50..2268);
}

/// Both parts as they are handed over, without a second network.
fn parts(song: &[f32], voice: &[f32]) -> (Vec<i16>, Vec<i16>) {
    let folder = tempfile::tempdir().unwrap();
    let (mut song, mut first) = (stored(folder.path(), "song", song), stored(folder.path(), "a", voice));
    let (mut sung, mut rest) = (Vec::new(), Vec::new());
    let mut meter = Meter { tell: &mut |_, _| true, step: Step::Joining, from: 0.0, to: 1.0 };
    join(&mut song, &mut first, None, &mut |v, r| {
        sung.extend_from_slice(v);
        rest.extend_from_slice(r);
        Ok(())
    }, &mut meter).unwrap();
    (sung, rest)
}

fn whole(x: &[f32]) -> Vec<i16> {
    x.iter().map(|x| (x * 32_768.0).round() as i16).collect()
}

#[test]
fn where_nobody_sings_the_accompaniment_is_the_song_bit_for_bit() {
    let mut noise = 1u32;
    let song: Vec<f32> = (0..400_006).map(|_| {
        noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (noise >> 8) as f32 / 8_388_608.0 - 1.0
    }).collect();
    // Sung in the middle only, across the edge between two pieces.
    let (from, to) = (60_000, 140_000);
    let voice: Vec<f32> = song.iter().enumerate().map(|(i, x)| if (from..to).contains(&i) { 0.6 * x } else { 0.0 }).collect();
    let (sung, rest) = parts(&song, &voice);
    let song = whole(&song);
    assert_eq!((sung.len(), rest.len()), (song.len(), song.len()));
    let near = 2 * 4096;
    assert!(rest[..from - near] == song[..from - near] && rest[to + near..] == song[to + near..]);
    assert!(sung[..from - near].iter().chain(&sung[to + near..]).all(|v| *v == 0));
    let level = |x: &[i16]| x.iter().map(|x| (*x as f64).powi(2)).sum::<f64>();
    let middle = from + near..to - near;
    assert!(level(&rest[middle.clone()]) < 0.05 * level(&song[middle]), "mostly voice: taken out altogether");
}

#[test]
fn voice_and_instruments_side_by_side_come_apart() {
    let frames = 200_001;
    let sound = |tones: [(f64, f64); 3]| -> Vec<f32> {
        (0..2 * frames).map(|i| tones.iter().map(|(hz, k)| (std::f64::consts::TAU * hz * (i / 2) as f64 / RATE as f64).sin() * k).sum::<f64>() as f32).collect()
    };
    let voice = sound([(440.0, 0.2), (2_640.0, 0.1), (7_000.0, 0.05)]);
    let band = sound([(110.0, 0.2), (1_000.0, 0.2), (4_400.0, 0.1)]);
    let song: Vec<f32> = voice.iter().zip(&band).map(|(a, b)| a + b).collect();
    let (sung, rest) = parts(&song, &voice);
    let inner = 20_000..2 * frames - 20_000;
    let off = |a: &[i16], b: &[f32]| largest(&a[inner.clone()].iter().map(|x| *x as f32 / 32_768.0).collect::<Vec<_>>(), &b[inner.clone()]);
    assert!(off(&rest, &band) < 0.006, "{}", off(&rest, &band));
    assert!(off(&sung, &voice) < 1e-4, "the voice stays as the network gave it");
}

#[test]
fn above_the_networks_range_the_voice_goes_on() {
    let frames = 200_000;
    let tone = |hz: f64, k: f64| -> Vec<f32> { (0..2 * frames).map(|i| ((std::f64::consts::TAU * hz * (i / 2) as f64 / RATE as f64).sin() * k) as f32).collect() };
    let add = |a: Vec<f32>, b: Vec<f32>| -> Vec<f32> { a.iter().zip(&b).map(|(a, b)| a + b).collect() };
    let level = |x: &[i16]| (x[20_000..2 * frames - 20_000].iter().map(|x| (*x as f64 / 32_768.0).powi(2)).sum::<f64>() / (2 * frames - 40_000) as f64).sqrt();
    // An s: strong at 8 kHz, and at 13 kHz, where the network is deaf.
    let (sung, rest) = parts(&add(tone(8_000.0, 0.2), tone(13_000.0, 0.1)), &tone(8_000.0, 0.2));
    assert!(level(&rest) < 0.012, "{}", level(&rest));
    assert!((level(&sung) - (0.02f64 + 0.005).sqrt()).abs() < 0.01, "{}", level(&sung));
    // A cymbal: nothing of the voice just below, so it stays.
    let (_, rest) = parts(&add(tone(400.0, 0.2), add(tone(8_000.0, 0.1), tone(13_000.0, 0.1))), &tone(400.0, 0.2));
    assert!((level(&rest) - 0.1).abs() < 0.004, "{}", level(&rest));
}

#[test]
fn a_missing_or_a_damaged_file_is_told_before_anything_starts() {
    let folder = tempfile::tempdir().unwrap();
    assert!(check(folder.path(), Mode::Fast).is_err());
    for (name, _) in FIRST {
        std::fs::write(folder.path().join(name), b"not a network").unwrap();
    }
    let said = check(folder.path(), Mode::Fast).unwrap_err().to_string();
    assert!(said.contains("damaged"), "{said}");
}
