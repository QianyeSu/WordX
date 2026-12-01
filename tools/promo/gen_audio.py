#!/usr/bin/env python3
"""Procedural 48 kHz stereo ambient-tech soundtrack for the 26s WordX promo."""

import sys

sys.dont_write_bytecode = True

import argparse
import math
import os
import struct
import tempfile
import wave

SAMPLE_RATE = 48000
DURATION_SEC = 26.0
TWO_PI = 2.0 * math.pi

# 4-bar cycle at 120 BPM (2.0s per chord, 8.0s full progression):
# Dm9 -> BbMaj7 -> C6 -> Am7
CHORDS = [
    (73.42, (293.66, 349.23, 440.00, 523.25, 659.25)),   # Dm9
    (58.27, (233.08, 293.66, 349.23, 440.00, 587.33)),   # BbMaj7
    (65.41, (261.63, 329.63, 392.00, 440.00, 523.25)),   # C6
    (55.00, (220.00, 261.63, 329.63, 392.00, 493.88)),   # Am7
]
ACT_BOUNDARIES = (4.0, 10.0, 17.0, 22.5)


def synthesize_audio() -> tuple[list[float], list[float]]:
    total_samples = int(SAMPLE_RATE * DURATION_SEC)
    left = [0.0] * total_samples
    right = [0.0] * total_samples

    lp_l = 0.0
    lp_r = 0.0
    rng = 0x13579BDF

    for i in range(total_samples):
        t = i / SAMPLE_RATE
        chord_idx = int(t // 2.0) % len(CHORDS)
        bass_hz, notes = CHORDS[chord_idx]
        chord_local_t = t % 2.0

        # Smooth chord crossfade envelope near 2s boundaries
        pad_env = min(1.0, chord_local_t / 0.18) * min(1.0, (2.0 - chord_local_t) / 0.18)

        # Warm sub-bass with subtle octave warmth
        sub_phase = TWO_PI * bass_hz * t
        sub = 0.24 * math.sin(sub_phase) + 0.06 * math.sin(2.0 * sub_phase)

        # Evolving detuned chord pad
        pad_l_raw = 0.0
        pad_r_raw = 0.0
        for idx, hz in enumerate(notes[:4]):
            detune = 1.0 + (idx - 1.5) * 0.0022
            pad_l_raw += math.sin(TWO_PI * hz * detune * t)
            pad_r_raw += math.sin(TWO_PI * hz * (2.0 - detune) * t)
        pad_l_raw *= 0.065 * (0.45 + 0.55 * pad_env)
        pad_r_raw *= 0.065 * (0.45 + 0.55 * pad_env)

        # Soft 1-pole low-pass filter on the pad
        cutoff = 0.06 + 0.03 * math.sin(TWO_PI * 0.125 * t)
        lp_l += cutoff * (pad_l_raw - lp_l)
        lp_r += cutoff * (pad_r_raw - lp_r)

        # Delicate plucked 16th-note arpeggio (0.125s step)
        step_idx = int(t / 0.125)
        step_t = t - step_idx * 0.125
        arp_hz = notes[step_idx % len(notes)]
        if step_idx % 8 == 7:
            arp_hz *= 2.0
        arp_env = math.exp(-step_t * 22.0) * min(1.0, step_t / 0.004)
        arp_sig = 0.095 * arp_env * (
            math.sin(TWO_PI * arp_hz * t) + 0.25 * math.sin(TWO_PI * 2.0 * arp_hz * t)
        )
        pan = 0.5 + 0.32 * math.sin(step_idx * 0.9)
        arp_l = arp_sig * (1.0 - pan) * 1.35
        arp_r = arp_sig * pan * 1.35

        # Muted kick on every 0.5s beat (120 BPM)
        beat_t = t % 0.5
        kick = 0.0
        if beat_t < 0.16:
            f_sweep = 48.0 + 78.0 * math.exp(-beat_t * 36.0)
            kick = 0.22 * math.exp(-beat_t * 20.0) * math.sin(TWO_PI * f_sweep * beat_t)

        # Soft off-beat hi-hat pulse at 0.25s
        hat_t = (t + 0.25) % 0.5
        hat = 0.0
        if hat_t < 0.045:
            rng = (1664525 * rng + 1013904223) & 0xFFFFFFFF
            noise = (rng / 0x7FFFFFFF) - 1.0
            hat = 0.038 * math.exp(-hat_t * 95.0) * noise

        # Subtle harmonic transition chimes at act boundaries
        chime_l = 0.0
        chime_r = 0.0
        for b in ACT_BOUNDARIES:
            dt = t - b
            if 0.0 <= dt < 1.1:
                c_env = math.exp(-dt * 4.2) * min(1.0, dt / 0.008)
                chime_l += 0.11 * c_env * math.sin(TWO_PI * 880.0 * dt)
                chime_r += 0.11 * c_env * math.sin(TWO_PI * 1318.51 * dt)

        # 0.25s fade-in and 0.6s fade-out
        env_master = 1.0
        if t < 0.25:
            env_master = t / 0.25
        elif t > DURATION_SEC - 0.6:
            env_master = max(0.0, (DURATION_SEC - t) / 0.6)

        l_val = (sub + lp_l + arp_l + kick + hat * 0.8 + chime_l) * env_master
        r_val = (sub + lp_r + arp_r + kick + hat * 1.1 + chime_r) * env_master
        left[i] = math.tanh(l_val)
        right[i] = math.tanh(r_val)

    # RMS normalize to ~ -16 LUFS (0.158 RMS) and cap peaks at <= 0.85
    sq_sum = 0.0
    for i in range(total_samples):
        sq_sum += 0.5 * (left[i] * left[i] + right[i] * right[i])
    rms = math.sqrt(sq_sum / max(1, total_samples))
    gain = 0.158 / max(rms, 1e-6)
    peak = max(max(abs(x) for x in left), max(abs(x) for x in right), 1e-6)
    if peak * gain > 0.85:
        gain = 0.85 / peak

    for i in range(total_samples):
        left[i] *= gain
        right[i] *= gain

    return left, right


def write_wav(path: str, left: list[float], right: list[float]) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    pcm = bytearray(len(left) * 4)
    for i, (lv, rv) in enumerate(zip(left, right)):
        li = max(-32767, min(32767, int(lv * 32767.0)))
        ri = max(-32767, min(32767, int(rv * 32767.0)))
        struct.pack_into("<hh", pcm, i * 4, li, ri)

    with wave.open(path, "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(SAMPLE_RATE)
        wf.writeframes(pcm)


def main() -> None:
    parser = argparse.ArgumentParser(description="Synthesize WordX promo soundtrack.")
    parser.add_argument(
        "--out",
        default=os.path.join(tempfile.gettempdir(), "wordx-promo-bgm.wav"),
        help="Output WAV path (set TMPDIR to an external scratch dir to avoid internal SSD writes).",
    )
    args = parser.parse_args()
    left, right = synthesize_audio()
    write_wav(args.out, left, right)
    print(f"Wrote {args.out} ({DURATION_SEC:.1f}s stereo @ {SAMPLE_RATE} Hz)")


if __name__ == "__main__":
    main()
