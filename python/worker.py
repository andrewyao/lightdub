#!/usr/bin/env python3
"""Long-lived JSON-lines worker for lightdub: local Whisper (STT) + Chatterbox (voice clone TTS).

Protocol: one JSON object per line on stdin, one JSON reply per line on stdout.
  {"cmd": "ping"}
  {"cmd": "transcribe", "audio": "<path>"}            -> {"ok": true, "words": [{text,start,end}]}
  {"cmd": "speak", "text": "...", "ref": "<path>", "out": "<path>"}  -> {"ok": true}
Everything the libraries print goes to stderr so stdout stays clean.
"""
import faulthandler
import json
import os
import sys
import traceback

PROTOCOL_OUT = sys.stdout
sys.stdout = sys.stderr
faulthandler.enable()  # native crashes leave a traceback in the worker log

WHISPER_MODEL = os.environ.get("LIGHTDUB_WHISPER_MODEL", "small.en")
# Whisper normally drops disfluencies. A prompt full of them nudges it to keep them verbatim,
# which is exactly what we need in order to find and fix them.
VERBATIM_PROMPT = "Umm, so, uh, let me think... like, I I think we should, uh, start here. Hmm, okay."

_whisper = None
_chatterbox = None
_aligner = None

# Whisper's word times are unreliable for short sounds like "um" (often near-zero length and
# shifted). CTC forced alignment gives each word a time known to fall inside it ("anchor").
ALIGN = os.environ.get("LIGHTDUB_ALIGN", "1") != "0"
ALIGN_GROUP_SECS = 40.0
ALIGN_PAD_SECS = 1.0


def reply(obj):
    PROTOCOL_OUT.write(json.dumps(obj) + "\n")
    PROTOCOL_OUT.flush()


def get_whisper():
    global _whisper
    if _whisper is None:
        from faster_whisper import WhisperModel

        _whisper = WhisperModel(WHISPER_MODEL, device="cpu", compute_type="int8")
    return _whisper


def get_chatterbox():
    global _chatterbox
    if _chatterbox is None:
        import torch
        from chatterbox.tts import ChatterboxTTS

        device = "mps" if torch.backends.mps.is_available() else "cpu"
        if device != "cpu":
            # Checkpoints were saved on CUDA; remap while loading.
            original_load = torch.load

            def patched_load(*args, **kwargs):
                kwargs.setdefault("map_location", torch.device(device))
                return original_load(*args, **kwargs)

            torch.load = patched_load
        _chatterbox = ChatterboxTTS.from_pretrained(device=device)
    return _chatterbox


def get_aligner():
    global _aligner
    if _aligner is None:
        import torchaudio

        bundle = torchaudio.pipelines.WAV2VEC2_ASR_BASE_960H
        _aligner = (bundle, bundle.get_model().eval())
    return _aligner


def align_group(wav, rate, group, model, index):
    """Set group[i]["anchor"] for words that have letters. `wav` is mono at the model's rate."""
    import re

    import torch
    import torchaudio

    t0 = max(0.0, group[0]["start"] - ALIGN_PAD_SECS)
    t1 = group[-1]["end"] + ALIGN_PAD_SECS
    clip = wav[:, int(t0 * rate) : int(t1 * rate)]
    with torch.inference_mode():
        emission, _ = model(clip)
        emission = torch.log_softmax(emission, dim=-1)

    spelled = [re.sub(r"[^A-Z']", "", w["text"].upper()) for w in group]
    use = [i for i, letters in enumerate(spelled) if letters]
    targets, owner = [], []
    for n, i in enumerate(use):
        for ch in spelled[i]:
            targets.append(index[ch])
            owner.append(n)
        if n != len(use) - 1:
            targets.append(index["|"])
            owner.append(-1)
    if not targets or len(targets) > emission.shape[1]:
        return
    aligned, scores = torchaudio.functional.forced_align(
        emission, torch.tensor([targets], dtype=torch.int32), blank=0
    )
    spans = torchaudio.functional.merge_tokens(aligned[0], scores[0].exp())
    frame = clip.shape[1] / rate / emission.shape[1]
    extent = {}
    for span, n in zip(spans, owner):
        if n >= 0:
            lo, hi = extent.get(n, (span.start, span.end))
            extent[n] = (min(lo, span.start), max(hi, span.end))
    for n, (lo, hi) in extent.items():
        group[use[n]]["anchor"] = round(t0 + (lo + hi) / 2 * frame, 3)


def add_anchors(audio_path, words):
    """Best effort: words keep their Whisper times and simply have no anchor if this fails."""
    if not ALIGN or not words:
        return
    try:
        import torchaudio

        bundle, model = get_aligner()
        wav, sr = torchaudio.load(audio_path)
        wav = wav.mean(0, keepdim=True)
        if sr != bundle.sample_rate:
            wav = torchaudio.functional.resample(wav, sr, bundle.sample_rate)
        index = {c: i for i, c in enumerate(bundle.get_labels())}
        i = 0
        while i < len(words):
            j = i
            while j + 1 < len(words) and words[j + 1]["end"] - words[i]["start"] < ALIGN_GROUP_SECS:
                j += 1
            try:
                align_group(wav, bundle.sample_rate, words[i : j + 1], model, index)
            except Exception:
                traceback.print_exc()
            i = j + 1
    except Exception:
        traceback.print_exc()


def transcribe(req):
    segments, _info = get_whisper().transcribe(
        req["audio"],
        word_timestamps=True,
        initial_prompt=VERBATIM_PROMPT,
        condition_on_previous_text=False,
        vad_filter=False,
    )
    words = []
    for seg in segments:
        for w in seg.words or []:
            text = w.word.strip()
            if text:
                words.append({"text": text, "start": float(w.start), "end": float(w.end)})
    add_anchors(req["audio"], words)
    return {"words": words}


def speak(req):
    import soundfile

    model = get_chatterbox()
    wav = model.generate(
        req["text"],
        audio_prompt_path=req["ref"],
        exaggeration=0.5,
        cfg_weight=0.5,
    )
    # soundfile (unlike torchaudio.save) honors an explicit format, so the cache extension doesn't matter.
    if hasattr(model, "device") and str(model.device) == "mps":
        import torch

        torch.mps.empty_cache()
    soundfile.write(req["out"], wav.squeeze().cpu().numpy(), model.sr, format="WAV", subtype="PCM_16")
    return {}


def warm(req):
    get_chatterbox()
    return {}


COMMANDS = {"ping": lambda req: {}, "warm": warm, "transcribe": transcribe, "speak": speak}


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            result = COMMANDS[req["cmd"]](req)
            reply({"ok": True, **result})
        except Exception as exc:  # report, keep serving
            traceback.print_exc()
            reply({"ok": False, "error": f"{type(exc).__name__}: {exc}"})


if __name__ == "__main__":
    main()
