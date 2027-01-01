//! Nothing that was recorded or edited may be lost when a disk is full, a
//! file is busy, or the program is closed at a bad moment.

use super::practice::tests::{sing_line_two_again, song_with_a_take};
use super::quick::tests::song as sung_song;
use super::*;
use session::NoteEdit;
use std::os::windows::fs::OpenOptionsExt;
use std::time::Duration;

const MS: Duration = Duration::from_millis(1);

/// Until the exact song is there, whatever is heard before it.
fn settle(song: &mut Song, settings: &Settings) {
    while song.building() || song.audition.converting.is_some() || song.audition.changing.is_some() {
        song.tick(settings).unwrap();
        std::thread::sleep(MS);
    }
    song.tick(settings).unwrap();
}

fn raise(song: &mut Song, settings: &Settings, i: usize, by: f32) {
    let note = song.sung_notes[i];
    let edit = NoteEdit { pitch: Some(note.placed + by), ..song.edit_of(&note) };
    song.set_edit(edit);
    song.refresh(settings);
}

/// From now on the project cannot be saved, as on a full disk.
fn no_room(song: &Song) -> std::path::PathBuf {
    let in_the_way = song.dir.root.join("project.json.tmp");
    std::fs::create_dir(&in_the_way).unwrap();
    in_the_way
}

/// The file as a virus scanner or a sync program may hold it.
fn held(file: &Path) -> std::fs::File {
    std::fs::OpenOptions::new().read(true).share_mode(0).open(file).unwrap()
}

/// The edits in the file, whoever's they are.
fn on_disk(song: &Song) -> Vec<NoteEdit> {
    let Ok(bytes) = std::fs::read(song.dir.root.join("note-edits.json")) else { return Vec::new() };
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["take"].as_str(), song.take.as_ref().map(|t| t.asset.id.as_str()));
    serde_json::from_value(value["edits"].clone()).unwrap()
}

fn recording_file(folder: &Path, level: f32) -> std::path::PathBuf {
    let file = folder.join("other.wav");
    let samples = (0..44_100 * 5).map(|i| level * (i as f32 * 0.03).sin()).collect();
    ams_media::write_wav(&file, &AudioBuffer { sample_rate: 44_100, channels: 1, samples }, ams_media::BitDepth::F32, false).unwrap();
    file
}

fn two_edits() -> Vec<NoteEdit> {
    vec![NoteEdit { start_secs: 1.0, pitch: Some(61.0), ..Default::default() }, NoteEdit { start_secs: 4.0, pitch: Some(62.0), ..Default::default() }]
}

/// The song opened again from its folder, as after a restart.
fn opened_again(root: &Path, settings: &Settings) -> Song {
    let (dir, _) = ProjectDir::open(root).unwrap();
    let parts = session::find_parts(&dir).unwrap();
    let melody = ams_sing::reference_melody(&dir, &parts.vocals).unwrap();
    let (backing, vocals) = (session::load_for_deck(&dir, &parts.accompaniment, 44_100).unwrap(), session::load_for_deck(&dir, &parts.vocals, 44_100).unwrap());
    Song::from_loaded(Loaded { dir, parts, melody, rate: 44_100, backing, vocals, key: None }, settings, &egui::Context::default()).unwrap()
}

#[test]
fn a_recording_that_cannot_be_stored_leaves_the_edits_of_the_old_one() {
    let (root, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut song, settings) = song_with_a_take(root.path());
    song.set_edits(two_edits());
    song.take_key = 2;
    let (id, previous) = (song.take.as_ref().unwrap().asset.id.clone(), song.previous.as_ref().map(|p| p.total));
    let file = recording_file(other.path(), 0.2);
    let in_the_way = no_room(&song);
    assert!(song.import_take_file(&file, &settings).is_err());
    assert_eq!(song.take.as_ref().unwrap().asset.id, id);
    assert_eq!(song.edits, two_edits());
    assert_eq!(on_disk(&song), two_edits());
    assert_eq!((song.take_key, song.previous.as_ref().map(|p| p.total)), (2, previous));
    // With room again it comes in, and nothing of the old take with it.
    std::fs::remove_dir(in_the_way).unwrap();
    song.import_take_file(&file, &settings).unwrap();
    assert!(song.take.as_ref().unwrap().asset.id != id && song.edits.is_empty() && song.take_key == song.key);
    assert!(!song.dir.root.join("note-edits.json").exists());
}

#[test]
fn a_line_sung_again_that_cannot_be_stored_waits_to_be_kept() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = song_with_a_take(root.path());
    song.set_edits(two_edits());
    let id = song.take.as_ref().unwrap().asset.id.clone();
    sing_line_two_again(&mut song, &settings);
    song.hear_punch(false);
    let previous = song.previous.as_ref().map(|p| p.total);
    let in_the_way = no_room(&song);
    assert!(song.keep_punch(&settings).is_err());
    assert!(song.punch_waiting(), "the new line is gone");
    assert_eq!(song.take.as_ref().unwrap().asset.id, id);
    assert_eq!(song.edits, two_edits());
    assert_eq!(on_disk(&song), two_edits());
    assert_eq!(song.previous.as_ref().map(|p| p.total), previous);
    assert_eq!(song.output_clips(16_000).unwrap().1, Some(0), "still hearing the old one");
    song.practice_upkeep(&settings).unwrap();
    assert!(song.punch_waiting());
    // Asked again with room: kept, with the edit outside the new part.
    std::fs::remove_dir(in_the_way).unwrap();
    assert!(!song.keep_punch(&settings).unwrap().is_empty());
    assert!(!song.punch_waiting() && song.take.as_ref().unwrap().asset.id != id);
    assert_eq!(song.edits, two_edits()[..1]);
    assert_eq!(on_disk(&song), two_edits()[..1]);
}

#[test]
fn edits_that_cannot_be_read_yet_are_never_written_over() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = song_with_a_take(root.path());
    song.set_edits(two_edits());
    let file = song.dir.root.join("note-edits.json");
    // Busy for a moment only: waited for, and nothing to say.
    let hold = held(&file);
    let waiting = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        drop(hold);
    });
    song.load_edits();
    waiting.join().unwrap();
    assert_eq!((song.edits.clone(), song.edits_unsaved.take()), (two_edits(), None));
    // Busy for longer, and meanwhile another note is changed.
    let hold = held(&file);
    song.load_edits();
    assert!(song.edits.is_empty() && song.edits_unsaved.take().is_some());
    let new = NoteEdit { start_secs: 7.0, pitch: Some(63.0), ..Default::default() };
    song.set_edit(new);
    assert!(song.edits_unsaved.take().is_some(), "it is said that it is not stored");
    drop(hold);
    let all: Vec<NoteEdit> = two_edits().into_iter().chain([new]).collect();
    let start = std::time::Instant::now();
    while song.edits != all && start.elapsed() < Duration::from_secs(6) {
        // This song has no backing to make a finished song of.
        let _ = song.tick(&settings);
        std::thread::sleep(MS);
    }
    assert_eq!(song.edits, all);
    assert_eq!(on_disk(&song), all);
    // Busy at first and then found to be damaged: that is said too.
    let whole = std::fs::read(&file).unwrap();
    std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
    let hold = held(&file);
    song.load_edits();
    assert!(song.edits_unsaved.take().is_some());
    drop(hold);
    song.keep_trying(&settings, true);
    assert!(song.edits_unsaved.take().is_some_and(|said| said.contains("note-edits.damaged.json")));
    std::fs::write(&file, &whole).unwrap();
    // An edit made after it can be read again, before anyone looked.
    let hold = held(&file);
    song.load_edits();
    drop(hold);
    let more = NoteEdit { start_secs: 4.0, pitch: Some(65.0), ..Default::default() };
    song.set_edit(more);
    assert_eq!(on_disk(&song), vec![two_edits()[0], more, new]);
}

#[test]
fn a_step_back_never_puts_the_edits_of_one_take_onto_another() {
    use crate::notes_edit::Change;
    let (root, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut app = crate::app::App::new(crate::app::Launch { lang: Some("zh-Hans".into()), ..Default::default() });
    let (song, settings) = song_with_a_take(root.path());
    app.song = Some(song);
    let mut acts = vec![];
    for edit in two_edits() {
        app.notes_change(Change::Set(edit), &mut acts);
    }
    assert!(app.can_undo_notes());
    // Another recording, as the button does it after the file dialog.
    app.song.as_mut().unwrap().import_take_file(&recording_file(other.path(), 0.2), &settings).unwrap();
    app.notes_change(Change::Undo, &mut acts);
    assert!(app.song.as_ref().unwrap().edits.is_empty(), "{:?}", app.song.as_ref().unwrap().edits);
    assert!(!app.can_undo_notes() && !app.undo_notes());
    // A line sung again: the edits in it do not come back.
    let root = tempfile::tempdir().unwrap();
    let (song, settings) = song_with_a_take(root.path());
    app.song = Some(song);
    for edit in two_edits() {
        app.notes_change(Change::Set(edit), &mut acts);
    }
    sing_line_two_again(app.song.as_mut().unwrap(), &settings);
    app.practise(crate::sing::Do::Keep);
    app.notes_change(Change::Undo, &mut acts);
    app.notes_change(Change::Undo, &mut acts);
    assert_eq!(app.song.as_ref().unwrap().edits, two_edits()[..1]);
}

#[test]
fn a_take_that_cannot_be_read_is_not_deleted_by_the_next_one() {
    let (root, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut song, settings) = sung_song(root.path());
    song.set_edits(two_edits());
    let edits = std::fs::read(song.edits_file()).unwrap();
    let file = song.dir.asset_path(&song.take.as_ref().unwrap().asset);
    drop(song);
    let hold = held(&file);
    let mut song = opened_again(root.path(), &settings);
    assert!(song.take.is_none());
    let (_, said) = song.keeping.said.take().unwrap_or_default();
    assert!(said.contains(&file.file_name().unwrap().to_string_lossy().into_owned()), "nothing said: {said:?}");
    song.import_take_file(&recording_file(other.path(), 0.2), &settings).unwrap();
    assert!(file.exists(), "the old recording is gone");
    let files = std::fs::read_dir(root.path()).unwrap().flatten().map(|e| e.path());
    assert!(files.filter(|f| f.is_file()).any(|f| std::fs::read(f).unwrap() == edits), "what was changed about it is gone");
    drop(hold);
    // In use only for a while, it comes back by itself, with its edits.
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = sung_song(root.path());
    song.set_edits(two_edits());
    settle(&mut song, &settings);
    let take = song.take.as_ref().unwrap().asset.clone();
    let hold = held(&song.dir.asset_path(&take));
    drop(song);
    let mut song = opened_again(root.path(), &settings);
    assert!(song.take.is_none() && song.edits.is_empty());
    drop(hold);
    song.keep_trying(&settings, true);
    assert_eq!(song.take.as_ref().map(|t| t.asset.id.clone()), Some(take.id));
    assert_eq!(song.edits, two_edits());
    settle(&mut song, &settings);
    assert!(song.finished_current());
}

#[test]
fn a_take_that_cannot_be_thrown_away_stays_as_it_was() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = song_with_a_take(root.path());
    sing_line_two_again(&mut song, &settings);
    let previous = song.previous.as_ref().map(|p| p.total);
    let in_the_way = no_room(&song);
    assert!(song.discard_take().is_err());
    assert!(song.take.is_some() && song.punch_waiting() && song.practice.note.is_none());
    assert_eq!(song.previous.as_ref().map(|p| p.total), previous);
    std::fs::remove_dir(in_the_way).unwrap();
    song.discard_take().unwrap();
    assert!(song.take.is_none() && !song.punch_waiting());
}

#[test]
fn the_edits_of_a_take_with_a_new_line_survive_the_program_ending_at_once() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = song_with_a_take(root.path());
    song.set_edits(two_edits());
    sing_line_two_again(&mut song, &settings);
    // The program ends when the take is stored and its edits are not yet:
    // here their file cannot be written.
    let hold = held(&song.dir.root.join("note-edits.json"));
    let _ = song.keep_punch(&settings);
    let id = song.take.as_ref().unwrap().asset.id.clone();
    let take = song.take.clone();
    drop(song);
    drop(hold);
    let (dir, _) = ProjectDir::open(root.path()).unwrap();
    assert!(dir.project.asset(&id).is_some());
    let other = tempfile::tempdir().unwrap();
    let (mut song, _) = song_with_a_take(other.path());
    (song.dir, song.take) = (dir, take);
    song.load_edits();
    assert_eq!(song.edits, two_edits()[..1]);
}

#[test]
fn a_change_is_only_heard_early_when_nothing_of_the_old_note_stays() {
    for (what, limiter, lufs, double, harmony, early) in [
        ("nothing", false, -14.0, false, false, true),
        ("limiter on, nothing to do", true, -14.0, false, false, true),
        ("limiter at work a little", true, -9.0, false, false, true),
        ("limiter at work a lot", true, -7.0, false, false, false),
        ("double", false, -14.0, true, false, false),
        ("harmony", false, -14.0, false, true, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut song, mut settings) = sung_song(root.path());
        (settings.studio.limiter, settings.studio.target_lufs) = (limiter, lufs);
        (song.voices.double, song.voices.harmony) = (double, harmony);
        song.refresh(&settings);
        settle(&mut song, &settings);
        raise(&mut song, &settings, 5, 2.0);
        let worked = song.mix.as_ref().unwrap().1.loudness.limiter_db;
        println!("{what}: limiter {worked:.1} dB, worked in early {}", song.audition.changing.is_some());
        assert_eq!(song.audition.changing.is_some(), early, "{what}, limiter {worked:.1} dB");
        settle(&mut song, &settings);
        assert!(song.finished_current(), "{what}");
    }
}

/// A song whose newest recording could not be written anywhere.
fn with_a_homeless_take(root: &Path) -> (Song, Settings, std::path::PathBuf) {
    let (mut song, settings) = sung_song(root);
    song.set_edits(two_edits());
    let in_the_way = no_room(&song);
    // The other disk is full too: a file where the folder should be.
    song.keeping.aside = Some(song.dir.root.join("project.json").join("unsaved"));
    let samples = (0..44_100 * 5).map(|i| 0.2 * (i as f32 * 0.03).sin()).collect();
    let raw = RawTake { samples: Arc::new(samples), rate: 44_100, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 };
    // As at the end of a recording.
    let (e, raw) = song.replace_take(raw, 3, Vec::new(), &settings).unwrap_err();
    let said = song.set_aside(raw, Some(3), e).to_string();
    assert!(said.contains("Sonatina"), "{said}");
    (song, settings, in_the_way)
}

#[test]
fn a_recording_with_room_nowhere_waits_in_memory_until_there_is() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings, in_the_way) = with_a_homeless_take(root.path());
    let old = song.take.as_ref().unwrap().asset.id.clone();
    assert!(song.closing_loses().is_some());
    assert!(!song.keep_trying(&settings, false), "not at every frame");
    assert!(!song.keep_trying(&settings, true));
    assert!(song.closing_loses().is_some() && song.edits == two_edits() && song.take.as_ref().unwrap().asset.id == old);
    std::fs::remove_dir(in_the_way).unwrap();
    assert!(song.keep_trying(&settings, true));
    assert!(song.closing_loses().is_none() && song.keeping.said.take().is_some());
    let id = song.take.as_ref().unwrap().asset.id.clone();
    assert!(id != old && song.edits.is_empty() && song.take_key == 3);
    settle(&mut song, &settings);
    drop(song);
    assert_eq!(opened_again(root.path(), &settings).take.unwrap().asset.id, id);
    // When another take has come since, it does not replace that one.
    let (root, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut song, settings, in_the_way) = with_a_homeless_take(root.path());
    std::fs::remove_dir(in_the_way).unwrap();
    song.import_take_file(&recording_file(other.path(), 0.1), &settings).unwrap();
    let id = song.take.as_ref().unwrap().asset.id.clone();
    song.keeping.aside = Some(other.path().join("unsaved"));
    assert!(!song.keep_trying(&settings, true) && song.closing_loses().is_none());
    assert_eq!(song.take.as_ref().unwrap().asset.id, id);
    let files: Vec<_> = std::fs::read_dir(other.path().join("unsaved")).unwrap().flatten().collect();
    assert_eq!(ams_media::decode_all(&files[0].path()).unwrap().samples.len(), 44_100 * 5);
}

#[test]
fn a_song_is_not_put_away_while_something_of_it_is_only_in_memory() {
    let root = tempfile::tempdir().unwrap();
    let mut app = crate::app::App::new(crate::app::Launch { lang: Some("zh-Hans".into()), ..Default::default() });
    let (mut song, settings) = song_with_a_take(root.path());
    assert!(song.closing_loses().is_none());
    sing_line_two_again(&mut song, &settings);
    app.song = Some(song);
    assert!(app.song_unsaved().is_some(), "a line waits to be kept");
    let song = app.song.as_mut().unwrap();
    song.undo_punch(&settings).unwrap();
    // Edits whose file cannot be written: tried once more before the answer.
    song.set_edits(two_edits());
    let hold = held(&song.dir.root.join("note-edits.json"));
    song.set_edits(two_edits()[..1].to_vec());
    assert!(app.song_unsaved().is_some());
    drop(hold);
    assert!(app.song_unsaved().is_none());
    assert_eq!(on_disk(app.song.as_ref().unwrap()), two_edits()[..1]);
}

#[test]
fn a_take_scored_in_another_way_is_said_once() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = sung_song(root.path());
    settle(&mut song, &settings);
    assert!(!song.rejudged);
    drop(song);
    assert!(!opened_again(root.path(), &settings).rejudged, "scored as it is now");
    // As an earlier version left it: it did not note down how it scored.
    let (mut dir, _) = ProjectDir::open(root.path()).unwrap();
    dir.project.extra.get_mut(KARAOKE).unwrap().as_object_mut().unwrap().remove("scored").unwrap();
    dir.save().unwrap();
    let mut song = opened_again(root.path(), &settings);
    assert!(song.rejudged);
    // Saved for another reason before it was said: it is still to be said.
    song.remember();
    song.dir.save().unwrap();
    drop(song);
    let mut song = opened_again(root.path(), &settings);
    assert!(song.rejudged);
    song.rejudged_said();
    assert!(!song.rejudged);
    drop(song);
    assert!(!opened_again(root.path(), &settings).rejudged);
}

/// Beside the song it is safe: Windows clears the folder of temporary files.
#[test]
fn a_recording_an_ended_run_left_in_the_song_stays_there() {
    let root = tempfile::tempdir().unwrap();
    let (song, settings) = sung_song(root.path());
    drop(song);
    let left = root.path().join("take-1790000000000.wav");
    std::fs::copy(recording_file(root.path(), 0.2), &left).unwrap();
    let sound = std::fs::read(&left).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::File::options().write(true).open(&left).unwrap().set_modified(old).unwrap();
    let said = opened_again(root.path(), &settings).keeping.said.take().unwrap().1;
    let kept = root.path().join("unsaved-take-1790000000000.wav");
    assert!(said.contains(&kept.display().to_string()), "{said}");
    assert!(std::fs::read(&kept).unwrap() == sound && !left.exists());
    // Said once; it stays.
    assert!(opened_again(root.path(), &settings).keeping.said.is_none() && kept.exists());
}

#[test]
fn the_take_is_in_memory_once() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = sung_song(root.path());
    settle(&mut song, &settings);
    let (take, raw) = (song.take.as_ref().unwrap(), song.raw_take.as_ref().unwrap());
    let kept = song.audition.listened.as_ref().unwrap().to(&song.dir, &take.asset).unwrap();
    assert!(Arc::ptr_eq(kept.samples(), &raw.samples));
    // It is what the file holds.
    let read = session::Listened::default().to(&song.dir, &take.asset).unwrap();
    assert!(read.samples() == kept.samples() && read.rate() == kept.rate());
}

/// Read by another program that lets others read, but neither write nor
/// replace: what sync and backup programs do.
fn being_read(file: &Path) -> std::fs::File {
    std::fs::OpenOptions::new().read(true).share_mode(1).open(file).unwrap()
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

/// With failures on the way the kept line is the same, sample for sample,
/// as without, and it can be listened to and undone meanwhile.
#[test]
fn a_line_kept_at_the_third_try_is_the_line_kept_at_once() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (mut plain, settings) = song_with_a_take(one.path());
    plain.set_edits(two_edits());
    sing_line_two_again(&mut plain, &settings);
    let said = plain.keep_punch(&settings).unwrap();
    let (mut song, _) = song_with_a_take(two.path());
    song.set_edits(two_edits());
    sing_line_two_again(&mut song, &settings);
    let hold = being_read(&two.path().join("project.json"));
    assert!(song.keep_punch(&settings).is_err());
    song.hear_punch(false);
    song.hear_punch(true);
    song.install_output(song.stems.clone(), song.rate, &settings).unwrap();
    assert!(song.keep_punch(&settings).is_err() && song.punch_waiting() && song.edits == two_edits());
    drop(hold);
    assert_eq!(song.keep_punch(&settings).unwrap(), said);
    assert!(song.raw_take.as_ref().unwrap().samples == plain.raw_take.as_ref().unwrap().samples);
    assert_eq!(song.take.as_ref().unwrap().asset.id, plain.take.as_ref().unwrap().asset.id);
    assert_eq!((song.edits.clone(), on_disk(&song)), (plain.edits.clone(), on_disk(&plain)));
    sing_line_two_again(&mut song, &settings);
    let (edits, id) = (song.edits.clone(), song.take.as_ref().unwrap().asset.id.clone());
    let hold = being_read(&two.path().join("project.json"));
    assert!(song.keep_punch(&settings).is_err());
    drop(hold);
    song.undo_punch(&settings).unwrap();
    assert!(song.closing_loses().is_none() && song.edits == edits && song.take.as_ref().unwrap().asset.id == id);
}

/// A file of edits that can be read, but not be replaced for a while.
#[test]
fn edits_that_cannot_be_written_yet_are_written_later_and_said_once() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = song_with_a_take(root.path());
    song.set_edits(two_edits());
    let hold = being_read(&root.path().join("note-edits.json"));
    song.load_edits();
    assert_eq!((song.edits.clone(), song.edits_unsaved.take()), (two_edits(), None));
    let more = NoteEdit { start_secs: 7.0, formant: 1.5, ..Default::default() };
    song.set_edit(more);
    assert!(song.edits_unsaved.take().is_some() && song.closing_loses().is_some());
    assert_eq!(on_disk(&song), two_edits(), "whole as it was");
    song.keep_trying(&settings, true);
    assert!(song.edits_unsaved.is_none() && song.closing_loses().is_some());
    drop(hold);
    song.keep_trying(&settings, true);
    assert!(song.closing_loses().is_none());
    assert_eq!(on_disk(&song), [two_edits(), vec![more]].concat());
    // Everything taken back while the file cannot be read: what nobody knew
    // of is not thrown away.
    let hold = held(&root.path().join("note-edits.json"));
    song.load_edits();
    song.set_edits(Vec::new());
    drop(hold);
    song.keep_trying(&settings, true);
    assert_eq!(song.edits, [two_edits(), vec![more]].concat());
}

/// The program really killed while a recording is being written.
#[test]
fn a_recording_whose_writing_was_killed_is_found() {
    let level = |i: usize| (i % 48_000) as f32 / 48_000.0;
    if let Some(path) = std::env::var_os("AMS_TEST_WRITE_UNTIL_KILLED") {
        let audio = AudioBuffer { sample_rate: 48_000, channels: 1, samples: (0..48_000 * 300).map(level).collect() };
        loop {
            ams_media::write_wav(Path::new(&path), &audio, ams_media::BitDepth::F32, false).unwrap();
        }
    }
    let root = tempfile::tempdir().unwrap();
    let (song, settings) = sung_song(root.path());
    drop(song);
    let take = root.path().join("take-1790000000000.wav");
    let mut writing = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["a_recording_whose_writing_was_killed_is_found", "--test-threads=1"]).env("AMS_TEST_WRITE_UNTIL_KILLED", &take)
        .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    while !std::fs::metadata(&take).is_ok_and(|m| m.len() > 10_000_000) {
        assert!(writing.try_wait().unwrap().is_none());
        std::thread::sleep(MS);
    }
    writing.kill().unwrap();
    writing.wait().unwrap();
    let written = std::fs::metadata(&take).unwrap().len();
    let old = std::time::SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options().write(true).open(&take).unwrap().set_modified(old).unwrap();
    let mut song = opened_again(root.path(), &settings);
    let kept = root.path().join("unsaved-take-1790000000000.wav");
    let (stays, said) = song.keeping.said.take().unwrap();
    assert!(stays && said.contains(&kept.display().to_string()), "{said}");
    let sound = ams_media::decode_all(&kept).unwrap().samples;
    assert!(sound.len() as u64 * 4 > written - 4096, "{} of {written}", sound.len());
    assert!(sound.iter().enumerate().all(|(i, s)| *s == level(i)));
    // It can be taken into the song.
    song.import_take_file(&kept, &settings).unwrap();
}

/// The first copy of a take that IS in the song, not deleted because a
/// scanner was reading it, is no interrupted recording.
#[test]
fn a_copy_of_the_take_that_stayed_is_not_a_lost_recording() {
    let root = tempfile::tempdir().unwrap();
    let (song, settings) = sung_song(root.path());
    let take = song.dir.asset_path(&song.take.as_ref().unwrap().asset);
    drop(song);
    let left = root.path().join("take-1790000000000.wav");
    std::fs::copy(&take, &left).unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options().write(true).open(&left).unwrap().set_modified(old).unwrap();
    let song = opened_again(root.path(), &settings);
    assert!(song.keeping.said.is_none() && song.take.is_some() && take.exists());
    assert!(!names(root.path()).iter().any(|n| n.contains("take-")));
}

/// As every new recording takes the place of the one before it.
#[test]
fn the_newest_of_the_recordings_without_room_becomes_the_take() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = song_with_a_take(root.path());
    let in_the_way = no_room(&song);
    song.keeping.aside = Some(song.dir.root.join("project.json").join("unsaved"));
    for level in [0.1f32, 0.2, 0.3] {
        let raw = RawTake { samples: Arc::new(vec![level; 16_000 * 2]), rate: 16_000, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 };
        let (e, raw) = song.replace_take(raw, 0, Vec::new(), &settings).unwrap_err();
        song.set_aside(raw, Some(0), e);
    }
    assert!(!song.keep_trying(&settings, true) && !song.keep_trying(&settings, true), "there is still no room");
    std::fs::remove_dir(in_the_way).unwrap();
    let aside = tempfile::tempdir().unwrap();
    song.keeping.aside = Some(aside.path().to_path_buf());
    assert!(song.keep_trying(&settings, true) && song.closing_loses().is_none());
    assert_eq!(song.raw_take.as_ref().unwrap().samples[0], 0.3);
    // Both, even when they are written within a millisecond.
    assert_eq!(names(aside.path()).len(), 2);
}

/// Unlike a whole take, a line being sung again was dropped without a word
/// when another song was opened before it could be listened to.
#[test]
fn another_song_waits_until_a_line_has_been_sung_again() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = song_with_a_take(root.path());
    song.loop_lines(1, 1);
    song.begin_punch(&settings).unwrap();
    let mut app = crate::app::App::new(crate::app::Launch { lang: Some("zh-Hans".into()), ..Default::default() });
    app.song = Some(song);
    assert!(app.song_unsaved().is_none(), "nothing sung yet");
    app.song.as_mut().unwrap().practice.punch.as_mut().unwrap().stage = Stage::Recording;
    assert!(app.song_unsaved().is_some());
}

/// Not in the folder of temporary files, which the system empties.
#[test]
fn a_take_cut_off_by_its_device_stays_with_the_song() {
    let root = tempfile::tempdir().unwrap();
    let (mut song, settings) = sung_song(root.path());
    let raw = RawTake { samples: Arc::new(vec![0.1; 44_100]), rate: 44_100, song_start_secs: 0.0, device_latency_secs: 0.0, dropped: 0 };
    let said = song.set_aside(raw, None, Error::Device("gone".into())).to_string();
    let kept: Vec<_> = names(root.path()).into_iter().filter(|n| n.contains("take-")).collect();
    assert!(kept.len() == 1 && said.contains(&kept[0]), "{kept:?} {said}");
    drop(song);
    // Named already: not said again as something found.
    assert!(opened_again(root.path(), &settings).keeping.said.is_none());
    assert_eq!(ams_media::decode_all(&root.path().join(&kept[0])).unwrap().samples.len(), 44_100);
}

/// A damaged recording is said in the user's language, without the
/// decoders' own words, and is not deleted by the next one.
#[test]
fn a_damaged_take_is_said_plainly_and_kept() {
    let (root, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (song, settings) = sung_song(root.path());
    let file = song.dir.asset_path(&song.take.as_ref().unwrap().asset);
    drop(song);
    std::fs::write(&file, b"no sound").unwrap();
    let mut song = opened_again(root.path(), &settings);
    let said = song.keeping.said.take().unwrap().1;
    assert!(said.contains(tr("文件已损坏")) && !said.contains("decoder") && !said.contains("FFmpeg"), "{said}");
    song.import_take_file(&recording_file(other.path(), 0.2), &settings).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"no sound");
}

/// Settings in use at two starts, one after the other: the user's own are
/// still there after the second.
#[test]
fn what_was_put_aside_is_not_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    Settings { latency_trim_ms: 37.0, ..Default::default() }.save(dir.path());
    for _ in 0..2 {
        let hold = held(&path);
        let now = Settings::load(dir.path());
        drop(hold);
        now.save(dir.path());
    }
    let trim = |name: &String| serde_json::from_slice::<Settings>(&std::fs::read(dir.path().join(name)).unwrap()).unwrap().latency_trim_ms;
    assert!(names(dir.path()).iter().any(|n| trim(n) == 37.0), "{:?}", names(dir.path()));
    // Read in the end: it is written like any other, nothing is put aside.
    let (hold, before) = (held(&path), names(dir.path()));
    Settings::load(dir.path());
    drop(hold);
    let read = Settings::load(dir.path());
    read.save(dir.path());
    assert_eq!(names(dir.path()), before);
    // A damaged one found at every start is copied once.
    std::fs::write(&path, b"{").unwrap();
    for _ in 0..3 {
        Settings::load(dir.path());
    }
    assert_eq!(names(dir.path()).len(), before.len() + 1);
}
