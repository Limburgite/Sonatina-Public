use ams_core::AudioBuffer;
use ams_media::{BitDepth, Tags};
use ams_sing::session::{export_tagged, ExportFormat::*, ExportSpec};
use std::process::Command;

#[test]
#[ignore = "requires FFmpeg and ffprobe with ALAC"]
fn compare_integer_exports() {
    let dir = tempfile::tempdir().unwrap();
    let tools = std::path::PathBuf::from(std::env::var_os("AMS_FFMPEG").unwrap());
    let mix = AudioBuffer {
        sample_rate: 48000, channels: 2,
        samples: (0..28800).flat_map(|i| {
            let t = i as f32 * std::f32::consts::TAU / 48000.;
            [0.71 * (443.*t).sin(), 0.41 * (1857.*t).cos()]
        }).collect(),
    };
    let tags = Tags { title: Some("声轨".into()), lyrics: Some("[00:00.01]Hi".into()), ..Tags::default() };
    for (rate,bits) in [(44100,16),(44100,24),(48000,24),(96000,24),(192000,24)] {
        let mut reference = Vec::new();
        for (format,codec) in [(Wav, if bits==16 {"pcm_s16le"} else {"pcm_s24le"}), (Flac,"flac"),(Alac,"alac")] {
            let spec = ExportSpec {format,depth:if bits==16 {BitDepth::I16} else {BitDepth::I24}, sample_rate:Some(rate)};
            let out = dir.path().join(format!("测 音.{}",format.extension()));
            export_tagged(&mix, &out, spec, &tags).unwrap();
            let probe = Command::new(tools.join("ffprobe")).args(["-v","error","-show_entries",
                "stream=codec_name,bits_per_raw_sample,bits_per_sample,sample_rate,channels:format_tags=title,lyrics","-of","default"])
                .arg(&out).output().unwrap();
            let info = String::from_utf8(probe.stdout).unwrap();
            println!("{info}");
            assert!(probe.status.success() && info.contains(&format!("codec_name={codec}")));
            assert!(info.contains(&format!("sample_rate={rate}")) && info.contains("channels=2"));
            assert!(info.contains(&format!("bits_per_raw_sample={bits}")) || info.contains(&format!("bits_per_sample={bits}")));
            if format != Wav { assert!(info.contains("声轨") && info.contains("[00:00.01]Hi")); }
            let pcm = Command::new(tools.join("ffmpeg")).args(["-v","error","-i"]).arg(out)
                .args(["-map","0:a:0","-f","s32le","-"]).output().unwrap();
            assert!(pcm.status.success() && pcm.stderr.is_empty());
            assert!((pcm.stdout.len() as i64/8 - rate as i64*3/5).abs() <= 1);
            if reference.is_empty() { reference=pcm.stdout; } else {
                assert!(reference==pcm.stdout,"PCM mismatch at {rate}/{bits} {codec}");
            }
        }
    }
}
