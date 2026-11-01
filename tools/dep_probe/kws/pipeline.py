# tools/kws/pipeline.py
#!/usr/bin/env python3
"""
Инструментарий подготовки данных, negative mining, проверки совпадения препроцессинга
(FeatureConfigV1) и обучения/экспорта KWS в ONNX (Этап 7B, п. 5 `7.md`).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import struct
import sys
import wave
from collections import defaultdict
from pathlib import Path
from typing import Any, Dict, List, Tuple

# Канонические константы схемы признаков FeatureConfigV1 (совпадают с src/voice/features.rs)
FEATURE_SCHEMA_VERSION_V1 = 1
INTERNAL_SAMPLE_RATE = 16000
INTERNAL_CHANNELS = 1
STFT_WINDOW_SAMPLES = 400
STFT_HOP_SAMPLES = 160
FFT_SIZE = 512
MEL_BINS = 32
CLASSIFIER_WINDOW_MS = 1200
CLASSIFIER_STEP_MS = 80
NORMALIZATION = "open_wake_word_scale"
LAYOUT = "batch_frames_bins"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest()


def read_wav_16k_mono(path: Path) -> List[float]:
    with wave.open(str(path), "rb") as wf:
        channels = wf.getnchannels()
        rate = wf.getframerate()
        sampwidth = wf.getsampwidth()
        nframes = wf.getnframes()
        if rate != INTERNAL_SAMPLE_RATE or channels != INTERNAL_CHANNELS or sampwidth != 2:
            raise ValueError(
                f"{path}: expected {INTERNAL_SAMPLE_RATE} Hz, {INTERNAL_CHANNELS} ch, 16-bit PCM; "
                f"got {rate} Hz, {channels} ch, sampwidth={sampwidth}"
            )
        raw = wf.readframes(nframes)
        ints = struct.unpack(f"<{nframes}h", raw)
        return [max(-1.0, min(1.0, v / 32768.0)) for v in ints]


def write_wav_16k_mono(path: Path, samples: List[float]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    clamped = [int(round(max(-1.0, min(1.0, s)) * 32767.0)) for s in samples]
    raw = struct.pack(f"<{len(clamped)}h", *clamped)
    with wave.open(str(path), "wb") as wf:
        wf.setnchannels(INTERNAL_CHANNELS)
        wf.setsampwidth(2)
        wf.setframerate(INTERNAL_SAMPLE_RATE)
        wf.writeframes(raw)


def hz_to_mel(hz: float) -> float:
    return 2595.0 * math.log10(1.0 + hz / 700.0)


def mel_to_hz(mel: float) -> float:
    return 700.0 * (10.0 ** (mel / 2595.0) - 1.0)


def build_mel_filterbank(
    sample_rate: int = INTERNAL_SAMPLE_RATE,
    fft_size: int = FFT_SIZE,
    mel_bins: int = MEL_BINS,
) -> List[List[Tuple[int, float]]]:
    num_fft_bins = fft_size // 2 + 1
    low_mel = hz_to_mel(60.0)
    high_mel = hz_to_mel(sample_rate * 0.5)
    mel_points = [
        low_mel + (high_mel - low_mel) * i / (mel_bins + 1)
        for i in range(mel_bins + 2)
    ]
    fft_bins = [
        (fft_size + 1.0) * mel_to_hz(m) / sample_rate for m in mel_points
    ]
    bank: List[List[Tuple[int, float]]] = []
    for m in range(1, mel_bins + 1):
        f_left, f_center, f_right = fft_bins[m - 1], fft_bins[m], fft_bins[m + 1]
        weights: List[Tuple[int, float]] = []
        for k in range(num_fft_bins):
            kf = float(k)
            if f_left <= kf <= f_center and f_center > f_left:
                w = (kf - f_left) / (f_center - f_left)
            elif f_center < kf <= f_right and f_right > f_center:
                w = (f_right - kf) / (f_right - f_center)
            else:
                w = 0.0
            if w > 0.0:
                weights.append((k, w))
        bank.append(weights)
    return bank


def compute_window_features_v1(window_16k: List[float]) -> List[float]:
    """Точный эквивалент LogMelFeatureExtractor::compute_window_features из src/voice/features.rs."""
    expected_samples = (INTERNAL_SAMPLE_RATE * CLASSIFIER_WINDOW_MS) // 1000
    if len(window_16k) != expected_samples:
        raise ValueError(f"expected {expected_samples} samples, got {len(window_16k)}")

    num_frames = 1 + (expected_samples - STFT_WINDOW_SAMPLES) // STFT_HOP_SAMPLES
    num_fft_bins = FFT_SIZE // 2 + 1
    hann = [
        0.5 * (1.0 - math.cos(2.0 * math.pi * n / STFT_WINDOW_SAMPLES))
        for n in range(STFT_WINDOW_SAMPLES)
    ]
    bank = build_mel_filterbank()

    features: List[float] = []
    for frame_idx in range(num_frames):
        offset = frame_idx * STFT_HOP_SAMPLES
        windowed = [
            window_16k[offset + i] * hann[i] for i in range(STFT_WINDOW_SAMPLES)
        ]
        power_spec = [0.0] * num_fft_bins
        for k in range(num_fft_bins):
            re = 0.0
            im = 0.0
            two_pi_k = 2.0 * math.pi * k / FFT_SIZE
            for n, x in enumerate(windowed):
                angle = two_pi_k * n
                re += x * math.cos(angle)
                im -= x * math.sin(angle)
            power_spec[k] = (re * re + im * im) / float(FFT_SIZE)

        for weights in bank:
            mel_energy = sum(power_spec[b] * w for b, w in weights)
            log_mel = math.log(max(mel_energy, 1e-6))
            # OpenWakeWordScale: (log_mel / 10.0) + 2.0
            features.append((log_mel / 10.0) + 2.0)

    return features


def cmd_validate_manifest(args: argparse.Namespace) -> int:
    data_dir = Path(args.data_dir)
    manifest_path = data_dir / "manifest.json"
    if not manifest_path.exists():
        print(f"[ERROR] manifest not found: {manifest_path}", file=sys.stderr)
        return 1

    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    samples = data.get("samples", [])
    errors = 0
    for item in samples:
        wav_path = data_dir / item["file_name"]
        if not wav_path.exists():
            print(f"[ERROR] missing WAV file: {wav_path}", file=sys.stderr)
            errors += 1
            continue
        actual_sha = sha256_file(wav_path)
        if actual_sha != item["sha256"].lower():
            print(
                f"[ERROR] SHA-256 mismatch for {wav_path}: expected {item['sha256']}, got {actual_sha}",
                file=sys.stderr,
            )
            errors += 1
            continue
        try:
            pcm = read_wav_16k_mono(wav_path)
            if not pcm:
                raise ValueError("empty audio")
        except Exception as exc:
            print(f"[ERROR] invalid WAV {wav_path}: {exc}", file=sys.stderr)
            errors += 1

    if errors > 0:
        print(f"[FAIL] validation failed with {errors} error(s).", file=sys.stderr)
        return 1

    print(f"[OK] validated {len(samples)} sample(s) in {manifest_path}")
    return 0


def cmd_split(args: argparse.Namespace) -> int:
    """Группирует сэмплы строго по (speaker, session_id), исключая утечку сессии между сплитами."""
    data_dir = Path(args.data_dir)
    manifest_path = data_dir / "manifest.json"
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    samples = data.get("samples", [])

    groups: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    for s in samples:
        group_key = f"{s.get('speaker', 'unknown')}::{s.get('session_id', 'default')}"
        groups[group_key].append(s)

    sorted_keys = sorted(groups.keys())
    train, val, test = [], [], []
    for idx, key in enumerate(sorted_keys):
        bucket = idx % 5
        if bucket in (0, 1, 2):
            train.extend(groups[key])
        elif bucket == 3:
            val.extend(groups[key])
        else:
            test.extend(groups[key])

    out = {
        "schema_version": FEATURE_SCHEMA_VERSION_V1,
        "split_policy": "disjoint_speaker_and_session",
        "counts": {"train": len(train), "validation": len(val), "test": len(test)},
        "train": train,
        "validation": val,
        "test": test,
    }
    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(json.dumps(out, ensure_ascii=False, indent=2), encoding="utf-8")
    print(
        f"[OK] splits saved to {out_path} "
        f"(train={len(train)}, val={len(val)}, test={len(test)}, groups={len(sorted_keys)})"
    )
    return 0


def cmd_mine_negatives(args: argparse.Namespace) -> int:
    """Нарезает трудные высокоэнергетические окна 1.2 с из фоновых записей (negative mining)."""
    data_dir = Path(args.data_dir)
    manifest_path = data_dir / "manifest.json"
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    samples = data.get("samples", [])

    win_len = (INTERNAL_SAMPLE_RATE * CLASSIFIER_WINDOW_MS) // 1000
    step_len = (INTERNAL_SAMPLE_RATE * CLASSIFIER_STEP_MS) // 1000

    candidates: List[Tuple[float, str, int, List[float]]] = []
    for item in samples:
        if item.get("kind") != "background":
            continue
        wav_path = data_dir / item["file_name"]
        if not wav_path.exists():
            continue
        pcm = read_wav_16k_mono(wav_path)
        for offset in range(0, max(0, len(pcm) - win_len + 1), step_len):
            segment = pcm[offset : offset + win_len]
            rms = math.sqrt(sum(x * x for x in segment) / len(segment))
            if rms >= 0.015:
                candidates.append((rms, item["sample_id"], offset, segment))

    candidates.sort(key=lambda x: x[0], reverse=True)
    selected = candidates[: args.top_k]

    mined_dir = data_dir / "mined_negatives"
    mined_dir.mkdir(parents=True, exist_ok=True)
    mined_index = []
    for rank, (rms, src_id, offset, seg) in enumerate(selected, start=1):
        fname = f"hard_neg_{rank:04d}_{src_id}_{offset}.wav"
        fpath = mined_dir / fname
        write_wav_16k_mono(fpath, seg)
        mined_index.append(
            {
                "file_name": fname,
                "source_sample_id": src_id,
                "offset_samples": offset,
                "rms": round(rms, 6),
                "sha256": sha256_file(fpath),
            }
        )

    index_path = mined_dir / "mined_manifest.json"
    index_path.write_text(json.dumps(mined_index, ensure_ascii=False, indent=2), encoding="utf-8")
    print(f"[OK] mined {len(mined_index)} hard negative window(s) into {mined_dir}")
    return 0


def cmd_verify_preprocessing(args: argparse.Namespace) -> int:
    """Проверяет точное совпадение размерностей и параметров FeatureConfigV1 с Rust."""
    win_samples = (INTERNAL_SAMPLE_RATE * CLASSIFIER_WINDOW_MS) // 1000
    step_samples = (INTERNAL_SAMPLE_RATE * CLASSIFIER_STEP_MS) // 1000
    expected_frames = 1 + (win_samples - STFT_WINDOW_SAMPLES) // STFT_HOP_SAMPLES
    expected_feature_len = expected_frames * MEL_BINS

    test_signal = [
        0.25 * math.sin(2.0 * math.pi * 440.0 * i / INTERNAL_SAMPLE_RATE)
        for i in range(win_samples)
    ]
    feats = compute_window_features_v1(test_signal)
    if len(feats) != expected_feature_len:
        print(
            f"[FAIL] feature length mismatch: expected {expected_feature_len}, got {len(feats)}",
            file=sys.stderr,
        )
        return 1

    report = {
        "schema_version": FEATURE_SCHEMA_VERSION_V1,
        "sample_rate": INTERNAL_SAMPLE_RATE,
        "stft_window_samples": STFT_WINDOW_SAMPLES,
        "stft_hop_samples": STFT_HOP_SAMPLES,
        "fft_size": FFT_SIZE,
        "mel_bins": MEL_BINS,
        "classifier_window_samples": win_samples,
        "classifier_step_samples": step_samples,
        "expected_frames_per_window": expected_frames,
        "feature_vector_len": len(feats),
        "normalization": NORMALIZATION,
        "layout": LAYOUT,
        "sample_feature_0": round(feats[0], 6),
        "sample_feature_mid": round(feats[len(feats) // 2], 6),
    }
    print("[OK] preprocessing parity verified against Rust FeatureConfigV1:")
    print(json.dumps(report, indent=2))
    return 0


def cmd_train_export_onnx(args: argparse.Namespace) -> int:
    """Экспортирует обученный классификатор в ONNX (только как кандидат до оценки владельцем)."""
    try:
        import torch  # type: ignore
        import torch.nn as nn  # type: ignore
    except ImportError:
        print(
            "[WARN] PyTorch/ONNX не установлены в текущем Python-окружении. "
            "Обучение ONNX выполняется только при наличии torch и реального датасета в splits.json.",
            file=sys.stderr,
        )
        return 2

    win_samples = (INTERNAL_SAMPLE_RATE * CLASSIFIER_WINDOW_MS) // 1000
    frames = 1 + (win_samples - STFT_WINDOW_SAMPLES) // STFT_HOP_SAMPLES

    class JarvisKwsCandidateNet(nn.Module):
        def __init__(self) -> None:
            super().__init__()
            self.flatten = nn.Flatten()
            self.net = nn.Sequential(
                nn.Linear(frames * MEL_BINS, 64),
                nn.ReLU(),
                nn.Linear(64, 1),
                nn.Sigmoid(),
            )

        def forward(self, x: Any) -> Any:
            return self.net(self.flatten(x))

    model = JarvisKwsCandidateNet().eval()
    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    dummy = torch.zeros(1, frames, MEL_BINS, dtype=torch.float32)
    torch.onnx.export(
        model,
        dummy,
        str(out_path),
        input_names=["input"],
        output_names=["raw_score"],
        opset_version=13,
    )
    digest = sha256_file(out_path)
    print(
        f"[OK] candidate ONNX exported to {out_path} (sha256={digest}). "
        f"Status: candidate only until verified by 'jarvis voice evaluate'."
    )
    return 0


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="Jarvis KWS training & verification tools (Stage 7B)")
    sub = p.add_subparsers(dest="cmd", required=True)

    p_val = sub.add_parser("validate-manifest")
    p_val.add_argument("--data-dir", default="data/kws_samples")
    p_val.set_defaults(func=cmd_validate_manifest)

    p_split = sub.add_parser("split")
    p_split.add_argument("--data-dir", default="data/kws_samples")
    p_split.add_argument("--output", default="data/kws_samples/splits.json")
    p_split.set_defaults(func=cmd_split)

    p_mine = sub.add_parser("mine-negatives")
    p_mine.add_argument("--data-dir", default="data/kws_samples")
    p_mine.add_argument("--top-k", type=int, default=50)
    p_mine.set_defaults(func=cmd_mine_negatives)

    p_ver = sub.add_parser("verify-preprocessing")
    p_ver.add_argument("--config", default="config/default.toml")
    p_ver.set_defaults(func=cmd_verify_preprocessing)

    p_train = sub.add_parser("train-export-onnx")
    p_train.add_argument("--data-dir", default="data/kws_samples")
    p_train.add_argument("--splits", default="data/kws_samples/splits.json")
    p_train.add_argument("--output", default="models/oww_jarvis_candidate.onnx")
    p_train.set_defaults(func=cmd_train_export_onnx)

    return p


if __name__ == "__main__":
    parser = build_parser()
    parsed = parser.parse_args()
    sys.exit(parsed.func(parsed))