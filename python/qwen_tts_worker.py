#!/usr/bin/env python3
"""Local Qwen3-TTS worker for YouTube Studio.

Reads one JSON request from stdin, loads the pinned Qwen3-TTS VoiceDesign model once,
synthesizes one sample or every script scene, and writes WAV files plus an explicit
per-segment generation config. It never silently falls back to another model or voice.
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import time
import traceback
import warnings
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))


def emit(prefix: str, payload: dict) -> None:
    print(prefix + json.dumps(payload, ensure_ascii=False), flush=True)


def fail(code: str, message: str, retryable: bool, guidance: str | None = None) -> None:
    payload = {"ok": False, "code": code, "message": message[:2000], "retryable": retryable}
    if guidance:
        payload["guidance"] = guidance
    emit("@studio-result ", payload)
    sys.exit(0)


def cache_revision(model_name: str) -> str:
    hub = Path(os.environ.get("HF_HOME") or (Path.home() / ".cache" / "huggingface")) / "hub"
    slug = "models--" + model_name.replace("/", "--")
    root = hub / slug
    ref = root / "refs" / "main"
    try:
        revision = ref.read_text().strip()
        if revision and (root / "snapshots" / revision).exists():
            return revision
    except Exception:
        pass
    try:
        snaps = sorted(p.name for p in (root / "snapshots").iterdir() if p.is_dir())
        if snaps:
            return snaps[-1]
    except Exception:
        pass
    return ""


def apply_speed(raw_path: Path, out_path: Path, speed: float) -> bool:
    if abs(speed - 1.0) < 1e-6:
        return False
    if not (0.5 <= speed <= 2.0):
        fail("tts_bad_request", f"Unsupported speed {speed}; must be between 0.5 and 2.0", False)
    tmp = out_path.with_suffix(".speed.wav")
    try:
        proc = subprocess.run(
            ["ffmpeg", "-y", "-loglevel", "error", "-i", str(raw_path), "-filter:a", f"atempo={speed:.6f}", str(tmp)],
            capture_output=True, text=True, timeout=120,
        )
        if proc.returncode != 0 or not tmp.exists():
            fail("tts_speed_failed", f"FFmpeg speed adjustment failed: {proc.stderr[:500]}", False,
                 "Set the voice profile speed to 1.0 or fix the FFmpeg installation.")
        tmp.replace(out_path)
        return True
    finally:
        if raw_path.exists():
            raw_path.unlink(missing_ok=True)
        if tmp.exists():
            tmp.unlink(missing_ok=True)


def main() -> None:
    try:
        raw = sys.stdin.read()
        req = json.loads(raw)
    except Exception as exc:  # noqa: BLE001
        fail("tts_bad_request", f"Invalid worker request: {exc}", False)

    mode = req.get("mode", "sample")
    model_name = (req.get("model") or "").strip()
    if not model_name:
        fail("voice_model_missing", "No pinned voice model was supplied", False,
             "Pin a voice model in the voice persona before generating audio.")
    provider = req.get("provider") or "qwen_tts"
    if provider != "qwen_tts":
        fail("voice_provider_unsupported", f"Unsupported voice provider: {provider}", False)
    pinned_revision = (req.get("model_revision") or "").strip()
    device = req.get("device") or "cuda:0"
    dtype_name = (req.get("dtype") or "bfloat16").lower()
    language = req.get("language") or "English"
    instruct = req.get("instruct") or ""
    dialect_accent = req.get("dialect_accent") or ""
    speaker_identity = req.get("speaker_identity") or ""
    speed = float(req.get("speed") if req.get("speed") is not None else 1.0)
    seed = req.get("seed")
    deterministic = bool(req.get("deterministic", True))
    supported_params = req.get("supported_params") or ["text", "language", "instruct", "speed"]
    output_dir = Path(req.get("output_dir") or ".")
    output_dir.mkdir(parents=True, exist_ok=True)

    try:
        import torch
        import soundfile as sf
        from qwen_tts import Qwen3TTSModel
    except Exception as exc:  # noqa: BLE001
        fail("tts_import_failed", f"Could not import Qwen3-TTS: {exc}", False,
             "Check the qwen.python setting and the Qwen3-TTS environment.")

    dtype = {"bfloat16": torch.bfloat16, "float16": torch.float16, "float32": torch.float32}.get(dtype_name)
    if dtype is None:
        fail("tts_bad_request", f"Unsupported dtype: {dtype_name}", False)
    if device.startswith("cuda") and not torch.cuda.is_available():
        fail("tts_gpu_unavailable", "CUDA was requested but no CUDA GPU is available", True,
             "Free the GPU or set qwen.device to cpu (slower).")

    actual_revision = cache_revision(model_name)
    if not actual_revision and os.environ.get("STUDIO_TTS_ALLOW_DOWNLOAD") != "1":
        fail("tts_model_unavailable",
             f"Pinned Qwen3-TTS model '{model_name}' is not present in the local cache",
             False,
             "Download the exact model explicitly (set STUDIO_TTS_ALLOW_DOWNLOAD=1 after approving storage) or choose a cached voice model.")
    if pinned_revision and actual_revision and pinned_revision != actual_revision:
        fail("tts_model_revision_mismatch",
             f"Cached model revision '{actual_revision}' does not match pinned revision '{pinned_revision}'",
             False,
             "Restore the pinned model revision or create a new voice profile and production.")
    if speed < 0.5 or speed > 2.0:
        fail("tts_bad_request", f"Unsupported speed {speed}; must be between 0.5 and 2.0", False)

    emit("@studio-progress ", {"pct": 5, "message": f"Loading pinned Qwen3-TTS model {model_name}"})
    started = time.time()
    try:
        load_kwargs = {"device_map": device, "dtype": dtype}
        if os.environ.get("STUDIO_TTS_ALLOW_DOWNLOAD") != "1":
            load_kwargs["local_files_only"] = True
        model = Qwen3TTSModel.from_pretrained(model_name, **load_kwargs)
    except Exception as exc:  # noqa: BLE001
        msg = str(exc)
        if "out of memory" in msg.lower():
            fail("tts_oom", f"Qwen3-TTS ran out of memory while loading: {msg}", True,
                 "Close other GPU applications and retry. The cached model needs roughly 4-5 GB of VRAM.")
        fail("tts_model_unavailable", f"Could not load pinned Qwen3-TTS model '{model_name}': {msg}", False,
             "Verify the cached model revision and the qwen.python environment in Settings.")
    emit("@studio-progress ", {"pct": 20, "message": "Model loaded", "load_seconds": round(time.time() - started, 1)})

    jobs: list[dict] = []
    if mode == "sample":
        text = (req.get("text") or "").strip()
        if not text:
            fail("tts_bad_request", "Sample text is empty", False)
        jobs.append({"id": "sample", "text": text, "path": str(output_dir / "sample.wav")})
    elif mode == "narrate":
        for idx, scene in enumerate(req.get("scenes") or [], start=1):
            text = (scene.get("text") or "").strip()
            if not text:
                continue
            scene_id = str(scene.get("id") or f"scene-{idx:02d}")
            safe = "".join(c if c.isalnum() or c in "-_" else "_" for c in scene_id)
            jobs.append({"id": scene_id, "text": text, "path": str(output_dir / f"{idx:03d}-{safe}.wav")})
        if not jobs:
            fail("tts_bad_request", "No narration scenes with text were provided", False)
    else:
        fail("tts_bad_request", f"Unsupported mode: {mode}", False)

    if seed is not None:
        try:
            seed_int = int(seed)
            torch.manual_seed(seed_int)
            if torch.cuda.is_available():
                torch.cuda.manual_seed_all(seed_int)
        except Exception as exc:  # noqa: BLE001
            fail("tts_bad_request", f"Invalid seed {seed!r}: {exc}", False)

    generation_base = {
        "provider": provider,
        "model": model_name,
        "model_revision": actual_revision,
        "persona_id": req.get("persona_id"),
        "persona_name": req.get("persona_name"),
        "speaker_identity": speaker_identity,
        "language": language,
        "instruct": instruct,
        "dialect_accent": dialect_accent,
        "speed": speed,
        "speed_applied": abs(speed - 1.0) > 1e-6,
        "seed": seed,
        "deterministic": deterministic,
        "decoding": "greedy" if deterministic else "sampled",
        "supported_params": supported_params,
        "requested_params": {
            "text": True, "language": language, "instruct": instruct,
            "dialect_accent": dialect_accent, "speaker_identity": speaker_identity,
            "speed": speed, "seed": seed,
        },
        "reproducibility": {
            "deterministic_decoding": deterministic,
            "seed": seed,
            "model_revision": actual_revision,
            "note": "Greedy decoding (do_sample=False) plus pinned model/input text/language/instruct makes output reproducible on the same environment. Speed uses FFmpeg atempo when != 1.0."
        },
        "approved_at": req.get("approved_at"),
        "approved_by": req.get("approved_by"),
    }
    if dialect_accent or speaker_identity:
        generation_base["unsupported_requested_fields"] = [
            k for k in ("dialect_accent", "speaker_identity") if (dialect_accent if k == "dialect_accent" else speaker_identity)
        ]

    results = []
    total = len(jobs)
    for idx, job in enumerate(jobs, start=1):
        emit("@studio-progress ", {"pct": 20 + int(75 * (idx - 1) / total),
                                   "message": f"Synthesizing {job['id']} ({idx}/{total})"})
        gen_cfg = dict(generation_base)
        gen_cfg["segment_id"] = job["id"]
        gen_cfg["text"] = job["text"]
        try:
            with warnings.catch_warnings():
                warnings.filterwarnings("ignore", category=UserWarning)
                call_kwargs = {
                    "text": job["text"],
                    "language": language,
                    "instruct": instruct,
                    "do_sample": not deterministic,
                }
                if seed is not None and not deterministic:
                    call_kwargs["generator"] = None
                wavs, sample_rate = model.generate_voice_design(**call_kwargs)
            if not wavs:
                fail("tts_empty_output", f"Qwen3-TTS returned no audio for {job['id']}", True)
            out_path = Path(job["path"])
            out_path.parent.mkdir(parents=True, exist_ok=True)
            if abs(speed - 1.0) > 1e-6:
                raw_path = out_path.with_suffix(".raw.wav")
                sf.write(str(raw_path), wavs[0], sample_rate)
                apply_speed(raw_path, out_path, speed)
            else:
                sf.write(str(out_path), wavs[0], sample_rate)
            results.append({"id": job["id"], "path": str(out_path), "sample_rate": int(sample_rate),
                            "text": job["text"], "generation_config": gen_cfg})
        except SystemExit:
            raise
        except Exception as exc:  # noqa: BLE001
            msg = str(exc)
            if "out of memory" in msg.lower():
                fail("tts_oom", f"Qwen3-TTS ran out of VRAM while synthesizing {job['id']}: {msg}", True,
                     "Close other GPU applications and retry. Narration is checkpointed per stage; earlier stages are preserved.")
            traceback.print_exc(file=sys.stderr)
            fail("tts_failed", f"Qwen3-TTS failed on {job['id']}: {msg}", True,
                 "Retry the stage. If the problem persists, check the daemon log for the worker stderr tail.")

    emit("@studio-progress ", {"pct": 100, "message": "Audio synthesis complete"})
    emit("@studio-result ", {"ok": True, "sample_rate": results[0]["sample_rate"] if results else 0,
                             "files": results, "seconds": round(time.time() - started, 1),
                             "model": model_name, "model_revision": actual_revision,
                             "generation_config": generation_base,
                             "reproducibility": generation_base["reproducibility"]})


if __name__ == "__main__":
    main()
