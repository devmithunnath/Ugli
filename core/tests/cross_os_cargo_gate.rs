//! Cross-OS Cargo dependency, VAD, speech module, and binary-suffix verification (`LITE-02`).

use ugli_core::{
    audio::vad::{VAD_SAMPLE_RATE, score_16k, speech_windows_for_asr},
    media::locate::{platform_exe_name, platform_exe_name_for_suffix},
    transcribe::{
        installation,
        whisper::{
            OfflineSpeechRequest, VERBATIM_DISFLUENCY_PROMPT, release_all_resident_decoders,
        },
    },
};

#[test]
fn platform_exe_suffix_handles_posix_and_windows_binaries() {
    assert_eq!(platform_exe_name_for_suffix("ffmpeg", ""), "ffmpeg");
    assert_eq!(
        platform_exe_name_for_suffix("ffprobe", ".exe"),
        "ffprobe.exe"
    );
    assert_eq!(
        platform_exe_name_for_suffix("ffmpeg.exe", ".exe"),
        "ffmpeg.exe"
    );
    assert_eq!(
        platform_exe_name_for_suffix("FFMPEG.EXE", ".exe"),
        "FFMPEG.EXE"
    );
    let host_ffmpeg = platform_exe_name("ffmpeg");
    assert!(host_ffmpeg.starts_with("ffmpeg"));
    if cfg!(windows) {
        assert!(host_ffmpeg.ends_with(".exe"));
    } else {
        assert_eq!(host_ffmpeg, "ffmpeg");
    }
}

#[test]
fn unlocked_speech_and_silero_vad_modules_operate_without_macos_gate() {
    // Verify `transcribe::whisper` and `transcribe::installation` types are public on all OSes.
    let _req = OfflineSpeechRequest::default();
    assert!(VERBATIM_DISFLUENCY_PROMPT.contains("Um"));
    assert_eq!(
        installation::OfflineModelPhase::Checking,
        installation::OfflineModelPhase::Checking
    );
    release_all_resident_decoders();

    // Verify embedded Silero VAD (`ggml-silero-v5.1.2.bin`) executes cross-platform.
    let silence = vec![0.0_f32; VAD_SAMPLE_RATE as usize];
    let probs = score_16k(&silence).expect("Silero VAD GGML must load on all supported OSes");
    assert!(!probs.is_empty());
    assert!(probs.iter().all(|&p| p < 0.20));
    let windows = speech_windows_for_asr(&silence).expect("VAD windowing must succeed");
    assert!(windows.is_empty());
}
