#!/usr/bin/env python3
"""Record the microphone to a WAV file through PortAudio.

ffmpeg's macOS audio capture silently drops ~10-17% of the samples (it overwrites buffers when
its reader is slow), which breaks sync with the video and leaves holes in the speech. PortAudio
delivers every sample.

usage: record_audio.py <out.wav> <device name or substring>
Writes "<out.wav>.start" with the wall-clock time (seconds since the epoch) of the first sample,
then records until it reads "q" on stdin (or stdin closes).
"""
import sys
import threading
import time
import wave

import sounddevice as sd

out_path, wanted = sys.argv[1], sys.argv[2]

device = None
for index, info in enumerate(sd.query_devices()):
    if info["max_input_channels"] > 0 and wanted.lower() in info["name"].lower():
        device = index
        break
if device is None:
    names = [d["name"] for d in sd.query_devices() if d["max_input_channels"] > 0]
    sys.exit(f"no input device matching {wanted!r}; have {names}")

rate = int(sd.query_devices(device)["default_samplerate"])
stop = threading.Event()
started = threading.Event()


def watch_stdin():
    for line in sys.stdin:
        if line.strip().lower() == "q":
            break
    stop.set()


threading.Thread(target=watch_stdin, daemon=True).start()

wav = wave.open(out_path, "wb")
wav.setnchannels(1)
wav.setsampwidth(2)
wav.setframerate(rate)


def callback(indata, frames, time_info, status):
    if status:
        print(f"audio status: {status}", file=sys.stderr, flush=True)
    if not started.is_set():
        # Wall-clock time of this block's first sample: now, minus how long ago the ADC captured it.
        first = time.time() - (time_info.currentTime - time_info.inputBufferAdcTime)
        with open(out_path + ".start", "w") as f:
            f.write(f"{first:.6f}\n")
        started.set()
    wav.writeframes(indata.tobytes())


with sd.InputStream(device=device, channels=1, samplerate=rate, dtype="int16", callback=callback):
    print(f"recording {sd.query_devices(device)['name']} at {rate} Hz", flush=True)
    stop.wait()

wav.close()
