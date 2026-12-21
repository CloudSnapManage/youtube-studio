use std::path::Path;
use studio_core::{StudioError, StudioResult};
use tokio::process::Command;

async fn run(program: &str, args: &[String], timeout_secs: u64) -> StudioResult<String> {
    let mut cmd = Command::new(program);
    cmd.args(args).kill_on_drop(true);
    let out = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| StudioError::new("media_timeout", format!("{program} timed out")).retryable(true))?
        .map_err(|e| StudioError::new("media_tool_missing", format!("Could not run {program}: {e}"))
            .guidance("Install FFmpeg and make sure it is on PATH."))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: String = stderr.chars().rev().take(1200).collect::<String>().chars().rev().collect();
        return Err(StudioError::new("ffmpeg_failed", format!("{program} failed: {}", tail.trim())).retryable(true));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub async fn probe_duration(path: &Path) -> StudioResult<f64> {
    let args = vec![
        "-v".into(), "error".into(),
        "-show_entries".into(), "format=duration".into(),
        "-of".into(), "default=nw=1:nk=1".into(),
        path.to_string_lossy().to_string(),
    ];
    let out = run("ffprobe", &args, 30).await?;
    out.trim().parse::<f64>().map_err(|_| StudioError::new("ffprobe_failed", "Could not parse media duration"))
}

pub async fn generate_silence(path: &Path, duration_secs: f64) -> StudioResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let dur = duration_secs.max(0.5);
    let args = vec![
        "-y".into(),
        "-f".into(), "lavfi".into(),
        "-i".into(), "anullsrc=r=24000:cl=mono".into(),
        "-t".into(), format!("{dur:.3}"),
        "-c:a".into(), "pcm_s16le".into(),
        path.to_string_lossy().to_string(),
    ];
    run("ffmpeg", &args, 60).await.map(|_| ())
}

pub async fn concat_wavs(inputs: &[String], output: &Path, normalize: bool) -> StudioResult<()> {
    if inputs.is_empty() {
        return Err(StudioError::new("ffmpeg_failed", "No audio inputs to concatenate"));
    }
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut args: Vec<String> = vec!["-y".into()];
    for i in inputs {
        args.push("-i".into());
        args.push(i.clone());
    }
    let filter = if inputs.len() == 1 {
        if normalize {
            "[0:a]loudnorm=I=-16:TP=-1.5:LRA=11[a]".to_string()
        } else {
            "[0:a]anull[a]".to_string()
        }
    } else {
        let labels: String = (0..inputs.len()).map(|i| format!("[{i}:a]")).collect();
        if normalize {
            format!("{labels}concat=n={}:v=0:a=1,loudnorm=I=-16:TP=-1.5:LRA=11[a]", inputs.len())
        } else {
            format!("{labels}concat=n={}:v=0:a=1[a]", inputs.len())
        }
    };
    args.extend([
        "-filter_complex".into(),
        filter,
        "-map".into(),
        "[a]".into(),
        "-ar".into(),
        "48000".into(),
        "-ac".into(),
        "2".into(),
        "-c:a".into(),
        "pcm_s16le".into(),
        output.to_string_lossy().to_string(),
    ]);
    run("ffmpeg", &args, 300).await.map(|_| ())
}

pub async fn normalize_narration(input: &Path, output: &Path) -> StudioResult<()> {
    concat_wavs(&[input.to_string_lossy().to_string()], output, true).await
}

pub async fn generate_test_video(output: &Path, width: u32, height: u32) -> StudioResult<()> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let args = vec![
        "-y".into(),
        "-f".into(), "lavfi".into(),
        "-i".into(), format!("color=c=0x0f1513:s={width}x{height}:r=30:d=2"),
        "-f".into(), "lavfi".into(),
        "-i".into(), "anullsrc=r=48000:cl=stereo".into(),
        "-shortest".into(),
        "-c:v".into(), "libx264".into(),
        "-pix_fmt".into(), "yuv420p".into(),
        "-preset".into(), "ultrafast".into(),
        "-c:a".into(), "aac".into(),
        "-movflags".into(), "+faststart".into(),
        output.to_string_lossy().to_string(),
    ];
    run("ffmpeg", &args, 120).await.map(|_| ())
}

pub async fn image_to_png(input: &Path, output: &Path, width: u32, height: u32) -> StudioResult<()> {
    let args = vec![
        "-y".into(),
        "-i".into(),
        input.to_string_lossy().to_string(),
        "-vf".into(),
        format!("scale={width}:{height}:force_original_aspect_ratio=increase,crop={width}:{height}"),
        "-frames:v".into(),
        "1".into(),
        output.to_string_lossy().to_string(),
    ];
    run("ffmpeg", &args, 60).await.map(|_| ())
}
