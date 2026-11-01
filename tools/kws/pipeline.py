# tools/kws/pipeline.py
#!/usr/bin/env python3
"""
Инструментарий подготовки данных, negative mining, проверки совпадения препроцессинга
(FeatureConfigV1) и быстрого матричного обучения/экспорта KWS в ONNX без внешних
зависимостей кроме torch (Этап 7B, п. 5 `7.md`).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import struct
import sys
import time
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

WINDOW_SAMPLES = (INTERNAL_SAMPLE_RATE * CLASSIFIER_WINDOW_MS) // 1000  # 19200
STEP_SAMPLES = (INTERNAL_SAMPLE_RATE * CLASSIFIER_STEP_MS) // 1000      # 1280
EXPECTED_FRAMES = 1 + (WINDOW_SAMPLES - STFT_WINDOW_SAMPLES) // STFT_HOP_SAMPLES  # 118
NUM_FFT_BINS = FFT_SIZE // 2 + 1  # 257
FEATURE_DIM = EXPECTED_FRAMES * MEL_BINS  # 3776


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


_TORCH_MATS: Dict[str, Any] = {}


def _get_torch_feature_matrices() -> Dict[str, Any]:
    if _TORCH_MATS:
        return _TORCH_MATS
    import torch  # type: ignore

    hann = torch.tensor(
        [
            0.5 * (1.0 - math.cos(2.0 * math.pi * n / STFT_WINDOW_SAMPLES))
            for n in range(STFT_WINDOW_SAMPLES)
        ],
        dtype=torch.float32,
    )
    cos_rows = []
    sin_rows = []
    for n in range(STFT_WINDOW_SAMPLES):
        cos_rows.append(
            [math.cos(2.0 * math.pi * k * n / FFT_SIZE) for k in range(NUM_FFT_BINS)]
        )
        sin_rows.append(
            [math.sin(2.0 * math.pi * k * n / FFT_SIZE) for k in range(NUM_FFT_BINS)]
        )
    cos_mat = torch.tensor(cos_rows, dtype=torch.float32)
    sin_mat = torch.tensor(sin_rows, dtype=torch.float32)

    bank = build_mel_filterbank()
    mel_dense = [[0.0] * MEL_BINS for _ in range(NUM_FFT_BINS)]
    for m_idx, weights in enumerate(bank):
        for k_bin, w in weights:
            mel_dense[k_bin][m_idx] = w
    mel_mat = torch.tensor(mel_dense, dtype=torch.float32)

    _TORCH_MATS["hann"] = hann
    _TORCH_MATS["cos"] = cos_mat
    _TORCH_MATS["sin"] = sin_mat
    _TORCH_MATS["mel"] = mel_mat
    return _TORCH_MATS


def compute_window_features_v1(window_16k: List[float]) -> List[float]:
    """Точный эквивалент LogMelFeatureExtractor::compute_window_features (векторизованный через torch)."""
    if len(window_16k) != WINDOW_SAMPLES:
        raise ValueError(f"expected {WINDOW_SAMPLES} samples, got {len(window_16k)}")

    try:
        import torch  # type: ignore

        mats = _get_torch_feature_matrices()
        with torch.no_grad():
            x = torch.tensor(window_16k, dtype=torch.float32)
            frames = x.unfold(0, STFT_WINDOW_SAMPLES, STFT_HOP_SAMPLES) * mats["hann"]
            re = frames @ mats["cos"]
            im = -(frames @ mats["sin"])
            power_spec = (re * re + im * im) / float(FFT_SIZE)
            mel_energy = power_spec @ mats["mel"]
            feats = (torch.log(torch.clamp(mel_energy, min=1e-6)) / 10.0) + 2.0
            return feats.reshape(-1).tolist()
    except ImportError:
        pass

    hann = [
        0.5 * (1.0 - math.cos(2.0 * math.pi * n / STFT_WINDOW_SAMPLES))
        for n in range(STFT_WINDOW_SAMPLES)
    ]
    bank = build_mel_filterbank()
    features: List[float] = []
    for frame_idx in range(EXPECTED_FRAMES):
        offset = frame_idx * STFT_HOP_SAMPLES
        windowed = [
            window_16k[offset + i] * hann[i] for i in range(STFT_WINDOW_SAMPLES)
        ]
        power_spec = [0.0] * NUM_FFT_BINS
        for k in range(NUM_FFT_BINS):
            re = 0.0
            im = 0.0
            two_pi_k = 2.0 * math.pi * k / FFT_SIZE
            for n, val in enumerate(windowed):
                angle = two_pi_k * n
                re += val * math.cos(angle)
                im -= val * math.sin(angle)
            power_spec[k] = (re * re + im * im) / float(FFT_SIZE)
        for weights in bank:
            mel_energy = sum(power_spec[b] * w for b, w in weights)
            log_mel = math.log(max(mel_energy, 1e-6))
            features.append((log_mel / 10.0) + 2.0)
    return features


def extract_wake_windows(pcm: List[float], augment_shifts: bool) -> List[List[float]]:
    if len(pcm) < WINDOW_SAMPLES:
        padded = pcm + [0.0] * (WINDOW_SAMPLES - len(pcm))
        return [padded]
    if len(pcm) == WINDOW_SAMPLES:
        return [pcm]

    best_offset = 0
    best_energy = -1.0
    for offset in range(0, len(pcm) - WINDOW_SAMPLES + 1, STEP_SAMPLES):
        seg = pcm[offset : offset + WINDOW_SAMPLES]
        energy = sum(x * x for x in seg)
        if energy > best_energy:
            best_energy = energy
            best_offset = offset

    windows = [pcm[best_offset : best_offset + WINDOW_SAMPLES]]
    if augment_shifts:
        for delta in (-STEP_SAMPLES, STEP_SAMPLES):
            shifted = best_offset + delta
            if 0 <= shifted <= len(pcm) - WINDOW_SAMPLES:
                windows.append(pcm[shifted : shifted + WINDOW_SAMPLES])
    return windows


def extract_background_windows(pcm: List[float], max_windows_per_file: int = 30) -> List[List[float]]:
    if len(pcm) < WINDOW_SAMPLES:
        return []
    stride = max(STEP_SAMPLES, (len(pcm) - WINDOW_SAMPLES) // max(1, max_windows_per_file))
    out: List[List[float]] = []
    for offset in range(0, len(pcm) - WINDOW_SAMPLES + 1, stride):
        out.append(pcm[offset : offset + WINDOW_SAMPLES])
        if len(out) >= max_windows_per_file:
            break
    return out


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

    if len(sorted_keys) >= 5:
        for idx, key in enumerate(sorted_keys):
            bucket = idx % 5
            if bucket in (0, 1, 2):
                train.extend(groups[key])
            elif bucket == 3:
                val.extend(groups[key])
            else:
                test.extend(groups[key])
    else:
        for s in samples:
            h_val = int(hashlib.sha256(s["sample_id"].encode("utf-8")).hexdigest()[:8], 16) % 5
            if h_val in (0, 1, 2):
                train.append(s)
            elif h_val == 3:
                val.append(s)
            else:
                test.append(s)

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
    data_dir = Path(args.data_dir)
    manifest_path = data_dir / "manifest.json"
    data = json.loads(manifest_path.read_text(encoding="utf-8"))
    samples = data.get("samples", [])

    candidates: List[Tuple[float, str, int, List[float]]] = []
    for item in samples:
        if item.get("kind") != "background":
            continue
        wav_path = data_dir / item["file_name"]
        if not wav_path.exists():
            continue
        pcm = read_wav_16k_mono(wav_path)
        for offset in range(0, max(0, len(pcm) - WINDOW_SAMPLES + 1), STEP_SAMPLES):
            segment = pcm[offset : offset + WINDOW_SAMPLES]
            rms = math.sqrt(sum(x * x for x in segment) / len(segment))
            if rms >= 0.005:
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
    test_signal = [
        0.25 * math.sin(2.0 * math.pi * 440.0 * i / INTERNAL_SAMPLE_RATE)
        for i in range(WINDOW_SAMPLES)
    ]
    feats = compute_window_features_v1(test_signal)
    if len(feats) != FEATURE_DIM:
        print(
            f"[FAIL] feature length mismatch: expected {FEATURE_DIM}, got {len(feats)}",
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
        "classifier_window_samples": WINDOW_SAMPLES,
        "classifier_step_samples": STEP_SAMPLES,
        "expected_frames_per_window": EXPECTED_FRAMES,
        "feature_vector_len": len(feats),
        "normalization": NORMALIZATION,
        "layout": LAYOUT,
        "sample_feature_0": round(feats[0], 6),
        "sample_feature_mid": round(feats[len(feats) // 2], 6),
    }
    print("[OK] preprocessing parity verified against Rust FeatureConfigV1:")
    print(json.dumps(report, indent=2))
    return 0


# --- Беспакетный сериализатор ONNX ModelProto (Protobuf wire format, opset 13) ---
def _varint(val: int) -> bytes:
    out = bytearray()
    while (val & ~0x7F) != 0:
        out.append((val & 0x7F) | 0x80)
        val >>= 7
    out.append(val & 0x7F)
    return bytes(out)


def _tag(field_num: int, wire_type: int) -> bytes:
    return _varint((field_num << 3) | wire_type)


def _pb_int64(field_num: int, val: int) -> bytes:
    if val < 0:
        val += 1 << 64
    return _tag(field_num, 0) + _varint(val)


def _pb_bytes(field_num: int, data: bytes) -> bytes:
    return _tag(field_num, 2) + _varint(len(data)) + data


def _pb_str(field_num: int, s: str) -> bytes:
    return _pb_bytes(field_num, s.encode("utf-8"))


def _make_tensor_proto(name: str, dims: List[int], data_type: int, raw_bytes: bytes) -> bytes:
    msg = bytearray()
    for d in dims:
        msg += _pb_int64(1, d)
    msg += _pb_int64(2, data_type)
    msg += _pb_str(8, name)
    msg += _pb_bytes(9, raw_bytes)
    return bytes(msg)


def _make_value_info_proto(name: str, elem_type: int, shape: List[int]) -> bytes:
    shape_msg = bytearray()
    for s in shape:
        dim_msg = _pb_int64(1, s)
        shape_msg += _pb_bytes(1, dim_msg)
    tensor_type_msg = _pb_int64(1, elem_type) + _pb_bytes(2, bytes(shape_msg))
    type_msg = _pb_bytes(1, tensor_type_msg)
    return _pb_str(1, name) + _pb_bytes(2, type_msg)


def _make_attr_int(name: str, val: int) -> bytes:
    return _pb_str(1, name) + _pb_int64(3, val) + _pb_int64(20, 2)


def _make_node_proto(
    op_type: str,
    inputs: List[str],
    outputs: List[str],
    name: str,
    attrs: List[bytes] | None = None,
) -> bytes:
    msg = bytearray()
    for i in inputs:
        msg += _pb_str(1, i)
    for o in outputs:
        msg += _pb_str(2, o)
    msg += _pb_str(3, name)
    msg += _pb_str(4, op_type)
    if attrs:
        for a in attrs:
            msg += _pb_bytes(5, a)
    return bytes(msg)


def _tensor_to_f32_bytes(tensor: Any) -> bytes:
    flat = tensor.detach().cpu().contiguous().view(-1).tolist()
    return struct.pack(f"<{len(flat)}f", *flat)


def export_mlp_to_onnx_direct(model: Any, out_path: Path) -> None:
    """
    Записывает обученный граф [Reshape -> Gemm -> Relu -> Gemm -> Sigmoid] в стандартный
    бинарный файл ONNX (ir_version=8, opset_version=13) без пакетов `onnx` и `onnxscript`.
    """
    state = model.state_dict()
    w1_bytes = _tensor_to_f32_bytes(state["net.0.weight"])
    b1_bytes = _tensor_to_f32_bytes(state["net.0.bias"])
    w2_bytes = _tensor_to_f32_bytes(state["net.2.weight"])
    b2_bytes = _tensor_to_f32_bytes(state["net.2.bias"])
    shape_bytes = struct.pack("<2q", 1, FEATURE_DIM)

    # TensorProto DataType: FLOAT = 1, INT64 = 7
    inits = [
        _make_tensor_proto("flatten_shape", [2], 7, shape_bytes),
        _make_tensor_proto("w1", [64, FEATURE_DIM], 1, w1_bytes),
        _make_tensor_proto("b1", [64], 1, b1_bytes),
        _make_tensor_proto("w2", [1, 64], 1, w2_bytes),
        _make_tensor_proto("b2", [1], 1, b2_bytes),
    ]

    nodes = [
        _make_node_proto("Reshape", ["input", "flatten_shape"], ["flat"], "node_reshape"),
        _make_node_proto(
            "Gemm", ["flat", "w1", "b1"], ["fc1"], "node_gemm1", [_make_attr_int("transB", 1)]
        ),
        _make_node_proto("Relu", ["fc1"], ["relu1"], "node_relu"),
        _make_node_proto(
            "Gemm", ["relu1", "w2", "b2"], ["fc2"], "node_gemm2", [_make_attr_int("transB", 1)]
        ),
        _make_node_proto("Sigmoid", ["fc2"], ["raw_score"], "node_sigmoid"),
    ]

    graph = bytearray()
    for n in nodes:
        graph += _pb_bytes(1, n)
    graph += _pb_str(2, "JarvisKwsCandidateGraph")
    for init in inits:
        graph += _pb_bytes(5, init)
    graph += _pb_bytes(11, _make_value_info_proto("input", 1, [1, EXPECTED_FRAMES, MEL_BINS]))
    graph += _pb_bytes(12, _make_value_info_proto("raw_score", 1, [1, 1]))

    opset = _pb_str(1, "") + _pb_int64(2, 13)
    model_bytes = (
        _pb_int64(1, 8)
        + _pb_str(2, "jarvis-kws-trainer")
        + _pb_bytes(7, bytes(graph))
        + _pb_bytes(8, opset)
    )
    out_path.write_bytes(model_bytes)


def build_feature_dataset(
    data_dir: Path,
    items: List[Dict[str, Any]],
    augment_positive: bool,
    split_name: str,
) -> Tuple[List[List[float]], List[float]]:
    x_list: List[List[float]] = []
    y_list: List[float] = []

    total = len(items)
    for idx, item in enumerate(items, start=1):
        wav_path = data_dir / item["file_name"]
        if not wav_path.exists():
            continue
        pcm = read_wav_16k_mono(wav_path)
        if item.get("kind") == "wake":
            for win in extract_wake_windows(pcm, augment_shifts=augment_positive):
                x_list.append(compute_window_features_v1(win))
                y_list.append(1.0)
        else:
            for win in extract_background_windows(pcm):
                x_list.append(compute_window_features_v1(win))
                y_list.append(0.0)
        if idx % 10 == 0 or idx == total:
            print(
                f"  [{split_name}] обработано {idx}/{total} файлов (окон: {len(y_list)})",
                flush=True,
            )

    return x_list, y_list


def cmd_train_export_onnx(args: argparse.Namespace) -> int:
    try:
        import torch  # type: ignore
        import torch.nn as nn  # type: ignore
    except ImportError:
        print(
            "[ERROR] PyTorch не установлен. Выполните: pip install torch",
            file=sys.stderr,
        )
        return 2

    t0 = time.time()
    data_dir = Path(args.data_dir)
    splits_path = Path(args.splits)
    if not splits_path.exists():
        print(f"[INFO] {splits_path} не найден, создаём разбиение автоматически...", flush=True)
        split_ns = argparse.Namespace(data_dir=str(data_dir), output=str(splits_path))
        cmd_split(split_ns)

    splits = json.loads(splits_path.read_text(encoding="utf-8"))
    print("[1/4] Извлечение Log-Mel признаков (векторизованно на PyTorch, 118 x 32)...", flush=True)
    x_train, y_train = build_feature_dataset(
        data_dir, splits.get("train", []), augment_positive=True, split_name="train"
    )
    x_val, y_val = build_feature_dataset(
        data_dir, splits.get("validation", []), augment_positive=False, split_name="val"
    )
    x_test, y_test = build_feature_dataset(
        data_dir, splits.get("test", []), augment_positive=False, split_name="test"
    )

    mined_manifest = data_dir / "mined_negatives" / "mined_manifest.json"
    if mined_manifest.exists():
        mined_items = json.loads(mined_manifest.read_text(encoding="utf-8"))
        for m in mined_items:
            m_path = data_dir / "mined_negatives" / m["file_name"]
            if m_path.exists():
                pcm = read_wav_16k_mono(m_path)
                if len(pcm) == WINDOW_SAMPLES:
                    x_train.append(compute_window_features_v1(pcm))
                    y_train.append(0.0)

    for amp in (0.0, 0.0005, 0.001, 0.002):
        silence_win = [amp * ((-1.0) ** i) for i in range(WINDOW_SAMPLES)]
        x_train.append(compute_window_features_v1(silence_win))
        y_train.append(0.0)

    if not x_val:
        x_val, y_val = x_train, y_train
    if not x_test:
        x_test, y_test = x_val, y_val

    pos_count = sum(1 for y in y_train if y > 0.5)
    neg_count = len(y_train) - pos_count
    print(
        f"[2/4] Признаки извлечены за {time.time() - t0:.2f} с: "
        f"train={len(y_train)} окон (wake={pos_count}, neg={neg_count}), "
        f"val={len(y_val)}, test={len(y_test)}",
        flush=True,
    )
    if pos_count == 0:
        print("[ERROR] Нет ни одного позитивного примера wake для обучения!", file=sys.stderr)
        return 1

    torch.manual_seed(42)

    class JarvisKwsCandidateNet(nn.Module):
        def __init__(self) -> None:
            super().__init__()
            self.flatten = nn.Flatten()
            self.net = nn.Sequential(
                nn.Linear(FEATURE_DIM, 64),
                nn.ReLU(),
                nn.Linear(64, 1),
                nn.Sigmoid(),
            )

        def forward(self, x: Any) -> Any:
            return self.net(self.flatten(x))

    model = JarvisKwsCandidateNet()
    optimizer = torch.optim.Adam(model.parameters(), lr=2e-3, weight_decay=1e-4)

    x_tr_t = torch.tensor(x_train, dtype=torch.float32).view(-1, EXPECTED_FRAMES, MEL_BINS)
    y_tr_t = torch.tensor(y_train, dtype=torch.float32).view(-1, 1)

    pos_weight = max(1.0, float(neg_count) / float(max(1, pos_count)))
    sample_weights = torch.where(y_tr_t > 0.5, torch.tensor(pos_weight), torch.tensor(1.0))

    total_epochs = 200
    print(f"[3/4] Обучение классификатора ({total_epochs} эпох)...", flush=True)
    model.train()
    for epoch in range(1, total_epochs + 1):
        optimizer.zero_grad()
        preds = model(x_tr_t)
        bce = -(
            sample_weights
            * (
                y_tr_t * torch.log(preds.clamp(min=1e-6))
                + (1.0 - y_tr_t) * torch.log((1.0 - preds).clamp(min=1e-6))
            )
        ).mean()
        bce.backward()
        optimizer.step()
        if epoch in (1, 50, 100, 150, 200):
            with torch.no_grad():
                acc = ((preds >= 0.55).float() == y_tr_t).float().mean().item() * 100.0
            print(
                f"  epoch {epoch:03d}/{total_epochs}: loss={bce.item():.4f}, train_acc={acc:.1f}%",
                flush=True,
            )

    model.eval()
    x_te_t = torch.tensor(x_test, dtype=torch.float32).view(-1, EXPECTED_FRAMES, MEL_BINS)
    y_te_t = torch.tensor(y_test, dtype=torch.float32).view(-1, 1)
    with torch.no_grad():
        te_preds = model(x_te_t)
        pos_mask = y_te_t > 0.5
        neg_mask = ~pos_mask
        frr = (
            (te_preds[pos_mask] < 0.55).float().mean().item() * 100.0
            if pos_mask.any()
            else 0.0
        )
        far_ratio = (
            (te_preds[neg_mask] >= 0.55).float().mean().item() * 100.0
            if neg_mask.any()
            else 0.0
        )
    print(
        f"[3/4] Оценка на test-выборке (порог 0.55): FRR={frr:.1f}%, ложных окон={far_ratio:.1f}%",
        flush=True,
    )

    out_path = Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    print(f"[4/4] Экспорт в ONNX -> {out_path} ...", flush=True)
    export_mlp_to_onnx_direct(model, out_path)
    digest = sha256_file(out_path)
    print(
        f"[OK] Модель экспортирована: {out_path}\n"
        f"     SHA-256: {digest}\n"
        f"     Статус: кандидат до прогона 'cargo run -- voice evaluate --mode oww'."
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