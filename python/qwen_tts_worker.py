#!/usr/bin/env python3
"""Local Qwen3-TTS worker for YouTube Studio.

Reads one JSON request from stdin, loads the cached Qwen3-TTS VoiceDesign model once,
synthesizes one sample or every script scene, and writes WAV files to the requested paths.
Only verified VoiceDesign parameters are accepted: text, language, instruct.
"""
from __future__ import annotations

import json
import os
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


def main() -> None:
    try:
        raw = sys.stdin.read()
        req = json.loads(raw)
    except Exception as exc:  # noqa: BLE001
        fail("tts_bad_request", f"Invalid worker request: {exc}", False)

    mode = req.get("mode", "sample")
    model_name = req.get("model") or "Qwen/Qwen3-TTS-12Hz-1.7B-VoiceDesign"
    device = req.get("device") or "cuda:0"
    dtype_name = (req.get("dtype") or "bfloat16").lower()
    language = req.get("language") or "English"
    instruct = req.get("instruct") or ""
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

    emit("@studio-progress ", {"pct": 5, "message": "Loading Qwen3-TTS VoiceDesign model"})
    started = time.time()
    try:
        model = Qwen3TTSModel.from_pretrained(model_name, device_map=device, dtype=dtype)
    except Exception as exc:  # noqa: BLE001
        msg = str(exc)
        if "out of memory" in msg.lower():
            fail("tts_oom", f"Qwen3-TTS ran out of memory while loading: {msg}", True,
                 "Close other GPU applications and retry. The cached model needs roughly 4-5 GB of VRAM.")
        fail("tts_load_failed", f"Could not load Qwen3-TTS model: {msg}", True,
             "Verify the cached model and the qwen.python environment in Settings.")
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

    results = []
    total = len(jobs)
    for idx, job in enumerate(jobs, start=1):
        emit("@studio-progress ", {"pct": 20 + int(75 * (idx - 1) / total),
                                   "message": f"Synthesizing {job['id']} ({idx}/{total})"})
        try:
            with warnings.catch_warnings():
                warnings.filterwarnings("ignore", category=UserWarning)
                wavs, sample_rate = model.generate_voice_design(
                    text=job["text"],
                    language=language,
                    instruct=instruct,
                )
            if not wavs:
                fail("tts_empty_output", f"Qwen3-TTS returned no audio for {job['id']}", True)
            out_path = Path(job["path"])
            out_path.parent.mkdir(parents=True, exist_ok=True)
            sf.write(str(out_path), wavs[0], sample_rate)
            results.append({"id": job["id"], "path": str(out_path), "sample_rate": int(sample_rate),
                            "text": job["text"]})
        except Exception as exc:  # noqa: BLE001
            msg = str(exc)
            if "out of memory" in msg.lower():
                fail("tts_oom", f"Qwen3-TTS ran out of VRAM while synthesizing {job['id']}: {msg}", True,
                     "Close other GPU applications and retry. Narration is checkpointed per stage; completed scenes are not reused across runs, but earlier stages are preserved.")
            traceback.print_exc(file=sys.stderr)
            fail("tts_failed", f"Qwen3-TTS failed on {job['id']}: {msg}", True,
                 "Retry the stage. If the problem persists, check the daemon log for the worker stderr tail.")

    emit("@studio-progress ", {"pct": 100, "message": "Audio synthesis complete"})
    emit("@studio-result ", {"ok": True, "sample_rate": results[0]["sample_rate"] if results else 0,
                             "files": results, "seconds": round(time.time() - started, 1)})


if __name__ == "__main__":
    main()
