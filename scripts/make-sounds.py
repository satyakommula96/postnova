#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Makes Postnova's sounds in resources/sounds: the new-mail chimes and
the meeting reminders, synthesised from scratch.

Each is soft (peaks at about -7 dBFS) and made only of sine partials with
smooth envelopes. Run it again after changing one:

    python3 scripts/make-sounds.py
"""
import math
import struct
import sys
import wave
from pathlib import Path

RATE = 48000


def tone(freq, start, length, decay, partials=((1.0, 1.0),), attack=0.006, vibrato=0.0):
    """A struck tone: `partials` are (frequency ratio, level); each upper
    partial dies away faster than the fundamental, as in a bell."""
    out = []
    for n in range(int(length * RATE)):
        t = n / RATE
        env = min(1.0, t / attack) * math.exp(-t / decay)
        wobble = 1.0 + vibrato * math.sin(2 * math.pi * 5.0 * t)
        s = 0.0
        for ratio, level in partials:
            fade = math.exp(-t * (ratio - 1.0) * 3.0)
            s += level * fade * math.sin(2 * math.pi * freq * ratio * wobble * t)
        out.append(env * s)
    return start, out


def mix(length, *tones):
    buf = [0.0] * int(length * RATE)
    for start, samples in tones:
        offset = int(start * RATE)
        for i, s in enumerate(samples):
            if offset + i < len(buf):
                buf[offset + i] += s
    # Fade the last 60 ms to silence, then bring the peak to about -7 dBFS.
    tail = int(0.06 * RATE)
    for i in range(tail):
        buf[-tail + i] *= 1.0 - i / tail
    peak = max(abs(s) for s in buf) or 1.0
    return [s * 0.45 / peak for s in buf]


def save(path, samples):
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(b"".join(struct.pack("<h", int(s * 32767)) for s in samples))


BELL = ((1.0, 1.0), (2.0, 0.25), (3.01, 0.08))
GLASS = ((1.0, 1.0), (2.76, 0.30), (5.40, 0.10))
WOOD = ((1.0, 1.0), (4.0, 0.20))

def drop(start, low, high, length=0.30, glide=0.045, decay=0.07):
    """A water drop: a quick upward glide in pitch that dies away."""
    out, phase = [], 0.0
    for n in range(int(length * RATE)):
        t = n / RATE
        freq = high if t >= glide else low + (high - low) * (t / glide) ** 0.5
        phase += 2 * math.pi * freq / RATE
        env = min(1.0, t / 0.003) * math.exp(-t / decay)
        out.append(env * (math.sin(phase) + 0.12 * math.sin(2 * phase)))
    return start, out


MAIL = {
    # Two soft notes rising a fourth, the second ringing longer.
    "rise": mix(
        0.75,
        tone(784.0, 0.00, 0.40, 0.12, BELL),  # G5
        tone(1046.5, 0.11, 0.64, 0.20, BELL),  # C6
    ),
    # One clear glass bell with a faint shimmer.
    "glass": mix(0.80, tone(1174.7, 0.00, 0.80, 0.24, GLASS, vibrato=0.0015)),  # D6
    # Three quick, light notes going up: C6, E6, G6.
    "arrive": mix(
        0.70,
        tone(1046.5, 0.00, 0.35, 0.07, WOOD, attack=0.003),
        tone(1318.5, 0.07, 0.35, 0.08, WOOD, attack=0.003),
        tone(1568.0, 0.14, 0.56, 0.16, WOOD, attack=0.003),
    ),

    # A single water drop, then a smaller one.
    "drop": mix(0.55, drop(0.00, 520.0, 1250.0), drop(0.16, 640.0, 1500.0, decay=0.05)),
    # Two light taps on the same note, like a knock on glass.
    "tap-tap": mix(
        0.50,
        tone(1318.5, 0.00, 0.22, 0.05, GLASS, attack=0.002),  # E6
        tone(1318.5, 0.12, 0.38, 0.09, GLASS, attack=0.002),
    ),
    # Two notes falling a fourth (C6, G5): a friendly "you've got mail".
    "fall": mix(
        0.75,
        tone(1046.5, 0.00, 0.40, 0.11, BELL),
        tone(784.0, 0.12, 0.63, 0.20, BELL),
    ),
    # Warm and low: two marimba notes a fifth apart (A5, E6).
    "warm": mix(
        0.65,
        tone(880.0, 0.00, 0.35, 0.08, WOOD, attack=0.004),
        tone(1318.5, 0.10, 0.55, 0.14, WOOD, attack=0.004),
    ),
    # A quick high sparkle falling (G6, E6, C6) with a touch of shimmer.
    "sparkle": mix(
        0.60,
        tone(1568.0, 0.00, 0.25, 0.05, GLASS, attack=0.002, vibrato=0.002),
        tone(1318.5, 0.05, 0.25, 0.05, GLASS, attack=0.002, vibrato=0.002),
        tone(1046.5, 0.10, 0.50, 0.14, GLASS, attack=0.002, vibrato=0.002),
    ),
    # One soft bell with a slow start, the gentlest of all (G5).
    "breeze": mix(0.85, tone(784.0, 0.00, 0.85, 0.22, BELL, attack=0.025)),
}

# Calendar reminders: lower and warmer than the mail chimes, a little
# longer, so a meeting about to start is not mistaken for new mail.
REMINDER = {
    # A soft two-tone "ding-dong", twice.
    "ding-dong": mix(
        1.35,
        tone(880.0, 0.00, 0.45, 0.14, BELL),  # A5
        tone(659.3, 0.22, 0.45, 0.16, BELL),  # E5
        tone(880.0, 0.62, 0.45, 0.14, BELL),
        tone(659.3, 0.84, 0.51, 0.20, BELL),
    ),
    # Three strikes of one warm bell, the last left to ring.
    "three-bells": mix(
        1.40,
        tone(698.5, 0.00, 0.40, 0.10, GLASS),  # F5
        tone(698.5, 0.30, 0.40, 0.10, GLASS),
        tone(698.5, 0.60, 0.80, 0.26, GLASS),
    ),
    # Four notes up (D, F#, A, D), then the top one held a moment.
    "gather": mix(
        1.30,
        tone(587.3, 0.00, 0.40, 0.09, WOOD, attack=0.004),  # D5
        tone(740.0, 0.09, 0.40, 0.09, WOOD, attack=0.004),  # F#5
        tone(880.0, 0.18, 0.40, 0.10, WOOD, attack=0.004),  # A5
        tone(1174.7, 0.27, 1.03, 0.30, BELL, attack=0.010),  # D6
    ),
    # A soft low gong that swells a little and rings out (A4).
    "gong": mix(
        1.45,
        tone(440.0, 0.00, 1.45, 0.40, ((1.0, 1.0), (2.0, 0.35), (2.76, 0.15), (4.07, 0.06)), attack=0.030, vibrato=0.0012),
    ),
    # A slow major chord that glows in, note by note (C5, E5, G5, C6).
    "glow": mix(
        1.45,
        tone(523.3, 0.00, 1.45, 0.38, BELL, attack=0.080),
        tone(659.3, 0.11, 1.34, 0.36, BELL, attack=0.080),
        tone(784.0, 0.22, 1.23, 0.34, BELL, attack=0.080),
        tone(1046.5, 0.33, 1.12, 0.32, BELL, attack=0.080),
    ),
    # Four bell notes stepping down to the home note (D6, B5, G5, D5).
    "steps": mix(
        1.30,
        tone(1174.7, 0.00, 0.40, 0.10, BELL),
        tone(987.8, 0.16, 0.40, 0.10, BELL),
        tone(784.0, 0.32, 0.40, 0.11, BELL),
        tone(587.3, 0.48, 0.82, 0.24, BELL),
    ),
    # A short rising fifth, twice, like a friendly "heads up" (C5, G5).
    "heads-up": mix(
        1.20,
        tone(523.3, 0.00, 0.30, 0.08, WOOD, attack=0.004),
        tone(784.0, 0.12, 0.40, 0.11, WOOD, attack=0.004),
        tone(523.3, 0.55, 0.30, 0.08, WOOD, attack=0.004),
        tone(784.0, 0.67, 0.53, 0.16, WOOD, attack=0.004),
    ),
    # Wind chimes: five glass notes from a pentatonic scale, loosely timed.
    "wind-chime": mix(
        1.45,
        tone(880.0, 0.00, 0.70, 0.20, GLASS, attack=0.003),  # A5
        tone(1174.7, 0.16, 0.70, 0.20, GLASS, attack=0.003),  # D6
        tone(987.8, 0.29, 0.70, 0.20, GLASS, attack=0.003),  # B5
        tone(1318.5, 0.48, 0.70, 0.20, GLASS, attack=0.003),  # E6
        tone(880.0, 0.65, 0.80, 0.26, GLASS, attack=0.003),  # A5
    ),
    # Three gentle pulses on one warm note, then three again (E5).
    "pulse": mix(
        1.35,
        *[tone(659.3, start, 0.20, 0.05, WOOD, attack=0.004)
          for start in (0.00, 0.14, 0.28, 0.70, 0.84, 0.98)],
    ),
}

if __name__ == "__main__":
    out = Path(__file__).resolve().parent.parent / "resources" / "sounds"
    out.mkdir(parents=True, exist_ok=True)
    for kind, table in (("mail", MAIL), ("reminder", REMINDER)):
        for name, samples in table.items():
            path = out / f"{kind}-{name}.wav"
            save(path, samples)
            print(f"{path.name}  {len(samples) / RATE:.2f}s")
