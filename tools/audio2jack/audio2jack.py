#!/usr/bin/env python3
"""
audio2jack — convert an audio track into a jukebox track for the cartridge's audio jack.

The UVMC2 has a 16-bit DAC on a jack of its own, and the debug cartridge plays the same sound
out of USB headphones: real audio, not the PSG. VPy plays it with the jukebox builtins
(MUSIC_TRACK, JUKEBOX_POS...; docs/MANUAL.md, "Jukebox"), which read `<dir>/<ID>.PCM` off the
SD card into the cartridge's PSRAM while it plays. This writes that file:

    "RJMU" | u32 samples | u32 hz | u32 loop sample | i16 loop predictor | u8 loop step index
           | u8 version (1) | padding to 32 bytes | the data
    the data: 4-bit IMA ADPCM, low nibble first, from predictor 0 and step index 0

(vpy_cli/src/c/vpy_jukebox.c reads it; its decoder and this encoder are the same arithmetic.)

THE RATE. The jack runs at 32 kHz, and a track at that rate is played sample for sample: the
default. Lower rates are resampled on the cartridge and take less of the card and the PSRAM:
a track gets 3 MB (2 MB on the debug cartridge), or 5 MB (3.5 MB) in a program with no effects
pack, and 32 kHz is 16 KB a second. The tool says how long a track may be at the rate chosen.

Usage:
  python3 audio2jack.py IN.(mp3|mov|wav|...) OUT.PCM [--rate 32000] [--loop SECONDS]
  python3 audio2jack.py IN OUT.PCM --preview preview.wav   # also hear it as the cartridge will

The file's name is its ID on the card: 8.3 (the UVMC2's FAT reader matches short names only),
so OUT is at most eight letters or digits, then .PCM.

Requires: ffmpeg on PATH. Pure-stdlib otherwise.
"""
import argparse
import os
import struct
import subprocess
import sys
import wave

FFMPEG = os.environ.get("FFMPEG", "ffmpeg")
JACK_RATE = 32000
HEADER = 32
PEAK = 0.89                       # -1 dB: the jukebox mixes the music at 3/4 under its effects
# The room a track has in the cartridge's PSRAM (vpy_jukebox.c: JB_SLOT_CAP and slot_cap)
ROOM = [("a UVMC2 program with no effects pack", 5 * 1024 * 1024),
        ("a UVMC2 program with effects", 3 * 1024 * 1024),
        ("the debug cartridge, no effects pack", 0x380000),
        ("the debug cartridge, with effects", 2 * 1024 * 1024)]

STEP = [7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60,
        66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371,
        408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707,
        1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484,
        7132, 7845, 8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385,
        24623, 27086, 29794, 32767]
DELTA = [-1, -1, -1, -1, 2, 4, 6, 8]


def decode(path, rate, start, duration):
    """`path` as mono s16le at `rate` Hz (ffmpeg); a list of ints."""
    cmd = [FFMPEG, "-v", "error"]
    if start > 0:
        cmd += ["-ss", str(start)]
    cmd += ["-i", path, "-vn", "-ac", "1", "-ar", str(rate), "-f", "s16le", "-acodec", "pcm_s16le"]
    if duration:
        cmd += ["-t", str(duration)]
    raw = subprocess.run(cmd + ["-"], check=True, stdout=subprocess.PIPE).stdout
    n = len(raw) // 2
    return list(struct.unpack("<%dh" % n, raw[: n * 2]))


def level(s):
    """To PEAK, never louder than the source allows without clipping."""
    top = max((abs(x) for x in s), default=0)
    if not top:
        return s
    g = PEAK * 32767 / top
    return [max(-32768, min(32767, int(round(x * g)))) for x in s]


def adpcm(samples):
    """IMA ADPCM; returns (data, state before each sample) -- the state is what a loop point
    needs to restart the decoder where it was."""
    pred, idx, nib, states = 0, 0, [], []
    for x in samples:
        states.append((pred, idx))
        st = STEP[idx]
        d = x - pred
        code = 0
        if d < 0:
            code, d = 8, -d
        if d >= st:
            code |= 4
            d -= st
        if d >= st >> 1:
            code |= 2
            d -= st >> 1
        if d >= st >> 2:
            code |= 1
        diff = st >> 3
        if code & 4:
            diff += st
        if code & 2:
            diff += st >> 1
        if code & 1:
            diff += st >> 2
        pred = max(-32768, min(32767, pred - diff if code & 8 else pred + diff))
        idx = max(0, min(88, idx + DELTA[code & 7]))
        nib.append(code)
    if len(nib) & 1:
        nib.append(0)
    return bytes(nib[i] | nib[i + 1] << 4 for i in range(0, len(nib), 2)), states


def unadpcm(data, n):
    """The cartridge's decoder (vpy_jukebox.c slot_src), for the preview."""
    pred, idx, out = 0, 0, []
    for i in range(n):
        code = (data[i >> 1] >> 4) if i & 1 else (data[i >> 1] & 15)
        st = STEP[idx]
        diff = st >> 3
        if code & 4:
            diff += st
        if code & 2:
            diff += st >> 1
        if code & 1:
            diff += st >> 2
        pred = max(-32768, min(32767, pred - diff if code & 8 else pred + diff))
        idx = max(0, min(88, idx + DELTA[code & 7]))
        out.append(pred)
    return out


def main():
    ap = argparse.ArgumentParser(description="Convert audio to a jukebox track (<ID>.PCM) for the cartridge's jack")
    ap.add_argument("input", help="input audio/video (anything ffmpeg decodes)")
    ap.add_argument("output", help="output <ID>.PCM (8.3: up to eight letters or digits)")
    ap.add_argument("--rate", type=int, default=JACK_RATE, help="sample rate in Hz (default 32000, the jack's)")
    ap.add_argument("--loop", type=float, default=None,
                    help="loop back to this point (seconds) at the end; default: from the top")
    ap.add_argument("--start", type=float, default=0.0, help="trim: start at this timestamp (seconds)")
    ap.add_argument("--duration", type=float, default=None, help="trim: only this many seconds")
    ap.add_argument("--preview", default=None, help="also write a .wav of what the cartridge will play")
    a = ap.parse_args()

    stem, ext = os.path.splitext(os.path.basename(a.output))
    if ext.upper() != ".PCM" or not (1 <= len(stem) <= 8) or not stem.replace("_", "").isalnum():
        sys.exit("audio2jack: the output must be <ID>.PCM, the ID up to eight letters, digits or _ "
                 "(the UVMC2's card reader finds 8.3 names only)")
    if not (4000 <= a.rate <= 96000):
        sys.exit("audio2jack: --rate must be 4000..96000")

    s = level(decode(a.input, a.rate, a.start, a.duration))
    if not s:
        sys.exit("audio2jack: no audio in " + a.input)
    data, states = adpcm(s)
    loop = 0
    if a.loop is not None:
        loop = max(0, min(len(s) - 1, int(round(a.loop * a.rate))))
    lp, li = states[loop]
    head = b"RJMU" + struct.pack("<IIIhBB", len(s), a.rate, loop, lp, li, 1)
    head += bytes(HEADER - len(head))
    with open(a.output, "wb") as f:
        f.write(head + data)

    size = HEADER + len(data)
    print(f"{a.output}: {len(s) / a.rate:.1f} s at {a.rate} Hz, {size} bytes", file=sys.stderr)
    for what, room in ROOM:
        verdict = "fits" if size <= room else f"does NOT fit: it is cut at {(room - HEADER) * 2 / a.rate:.0f} s"
        print(f"  {what}: {room // 1024} KB, {verdict}", file=sys.stderr)
    if a.preview:
        with wave.open(a.preview, "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(a.rate)
            w.writeframes(struct.pack("<%dh" % len(s), *unadpcm(data, len(s))))
        print(f"  preview: {a.preview}", file=sys.stderr)


if __name__ == "__main__":
    main()
