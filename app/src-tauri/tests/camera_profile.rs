//! "Share camera settings" through the real job. The clip is made at test time; skipped when ffmpeg is
//! missing or lacks x264.

use std::process::Command;
use std::time::{Duration, Instant};

use footagefix_app_lib::job::JobHandle;

#[test]
fn a_healthy_file_offers_its_camera_settings() {
    footagefix_core::init();
    let dir = tempfile::tempdir().unwrap();
    let at = |n: &str| dir.path().join(n);
    let clip = at("Sam Smith.mp4");
    let ok = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc=size=320x240:rate=25:duration=2")
        .args(["-pix_fmt", "yuv420p", "-c:v", "libx264"])
        .args(["-metadata", "title=Sam Smith", "-fflags", "+bitexact"])
        .arg(&clip)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg or x264 is missing; skipped");
        return;
    }
    let job = JobHandle::start(at("job"), at("settings.json"), at("out"));
    job.add_paths(vec![clip]);
    let end = Instant::now() + Duration::from_secs(120);
    let read = loop {
        match (0..4).find_map(|id| job.detail(id)) {
            Some(d) if !d.format.is_empty() => break d,
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
        assert!(Instant::now() < end, "the file was not read");
    };
    assert!(read.can_share, "{}", read.headline);
    let p = job.camera_profile(read.id).unwrap();
    assert!(p.text.contains("H.264 320x240 25 fps"), "{}", p.text);
    assert!(!p.text.contains("Sam"), "{}", p.text);
    assert!(p.unnamed && !p.known);
    assert_eq!(p.form, "camera-profile.yml");
    job.shutdown(Duration::from_secs(5));
}
