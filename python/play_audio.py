#!/usr/bin/env python3
"""Bounded PortAudio playback on the recording clock. JSON plans enter on stdin.

The first line is {plan, from}; later lines replace the plan without restarting audio.
Position messages on stdout use the device's DAC clock, not process launch time.
"""
import array
import collections
import json
import queue
import sys
import threading
import time
import wave

RATE = 44100
BLOCK = 2205


class Reader:
    def __init__(self):
        self.files = collections.OrderedDict()

    def close(self):
        for f in self.files.values():
            f.close()

    def read(self, path, start, count):
        if path not in self.files:
            f = wave.open(path, "rb")
            if (f.getnchannels(), f.getsampwidth(), f.getframerate()) != (1, 2, RATE):
                f.close()
                raise ValueError("expected mono 44.1kHz PCM16 audio")
            self.files[path] = f
            if len(self.files) > 4:
                self.files.popitem(last=False)[1].close()
        f = self.files[path]
        self.files.move_to_end(path)
        f.setpos(min(start, f.getnframes()))
        values = array.array("h", f.readframes(count))
        values.extend([0] * (count - len(values)))
        return values

    def block(self, plan, start, count):
        end = start + count
        values = self.read(plan["base"], start, count) if plan["base"] else array.array("h", [0]) * count
        for clip in plan["clips"]:
            lo, hi = round(clip["start"] * RATE), round(clip["end"] * RATE)
            a, b = max(start, lo), min(end, hi)
            if a >= b:
                continue
            if not clip["wav"]:
                return None
            values[a-start:b-start] = self.read(clip["wav"], a-lo, b-a)
        for lo, hi in plan["mutes"]:
            a, b = max(start, round(lo * RATE)), min(end, round(hi * RATE))
            for i in range(a, b):
                edge = max(0.0, min(i / RATE - lo, hi - i / RATE))
                values[i-start] = round(values[i-start] * max(0.0, min(1.0, 1.0-edge/0.005)))
        return values.tobytes()


def main():
    import sounddevice as sd

    initial = json.loads(sys.stdin.readline())
    state = {"plan": initial["plan"], "clock": None, "position": initial["from"], "ending": False, "error": None}
    stopped = threading.Event()
    blocks = queue.Queue(maxsize=8)  # 400 ms, regardless of recording length

    def updates():
        for line in sys.stdin:
            try:
                state["plan"] = json.loads(line)["plan"]
            except Exception as exc:
                state["error"] = str(exc)
        stopped.set()

    def produce():
        reader = Reader()
        pos = round(initial["from"] * RATE)
        try:
            while not stopped.is_set():
                plan = state["plan"]
                count = min(BLOCK, max(0, round(plan["duration"] * RATE)-pos))
                # End exactly at a not-yet-ready boundary, even inside a device block.
                boundary = next((round(c["start"]*RATE) for c in plan["clips"] if not c["wav"] and round(c["end"]*RATE) > pos), None)
                if boundary is not None:
                    count = min(count, max(0, boundary-pos))
                if count == 0:
                    # Give newly ready sections until the playhead reaches this boundary.
                    if pos / RATE > state["position"] + 0.02:
                        time.sleep(0.01)
                        continue
                    blocks.put(None)
                    return
                data = reader.block(plan, pos, count)
                if data is None:
                    raise ValueError("section is not ready")
                blocks.put((pos / RATE, count, data))
                pos += count
        except Exception as exc:
            state["error"] = str(exc)
        finally:
            reader.close()

    def callback(outdata, frames, timing, status):
        outdata[:] = bytes(len(outdata))
        if state["ending"]:
            return
        try:
            block = blocks.get_nowait()
        except queue.Empty:
            return  # underrun: audio/video clock stays at the last delivered sample
        if block is None:
            state["ending"] = True
            return
        pos, count, data = block
        outdata[:len(data)] = data
        state["clock"] = (timing.outputBufferDacTime, pos, count / RATE)

    threading.Thread(target=updates, daemon=True).start()
    threading.Thread(target=produce, daemon=True).start()
    with sd.RawOutputStream(samplerate=RATE, channels=1, dtype="int16", blocksize=BLOCK, callback=callback) as stream:
        while not stopped.is_set():
            clock = state["clock"]
            if clock:
                dac, pos, duration = clock
                state["position"] = max(state["position"], pos + min(duration, stream.time-dac))
            done = state["ending"] and (not clock or stream.time >= clock[0]+clock[2])
            print(json.dumps({"pos": state["position"], "done": done, "error": state["error"]}), flush=True)
            if done or state["error"]:
                break
            time.sleep(0.02)
    stopped.set()


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(json.dumps({"pos": 0, "done": True, "error": str(exc)}), flush=True)
        sys.exit(1)
