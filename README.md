# lightdub

Record your screen while talking, then clean up or regenerate the narration without re-recording.

## Workflow

1. Record or import. Lightdub transcribes the recording and mutes confidently detected filler sounds, without cutting video or changing its duration. Other wording and pauses stay unchanged. Click a muted word to restore it.
2. If that is enough, choose **Export Initial** below the transcript in the **Initial Transcript** tab, next to **Generate Transcript**. This path needs no Claude rewrite or voice synthesis.
3. Otherwise, choose **Generate Transcript**. The button disappears and the **Regenerated Transcript** tab opens with a spinner while Lightdub rewrites the transcript into professional sections that keep their original video intervals. Review and edit the resulting text, then choose **Generate Voice** below the editors.
4. Ready sections appear on the waveform immediately. Click a ready section or **Listen** to audition it while the rest generates. Playback pauses at an unfinished section. The percentage counts ready narration words divided by all current narration words; it is not a time estimate.
5. Edit sections and choose **Generate Voice** to generate missing or changed audio. Use **Retry section** for a failed section. **Stop generation** stops new work and waits for in-flight provider calls. Completed sections are saved; reopen and choose **Generate Voice** to finish remaining sections after an interruption.
6. **Initial Transcript** is the only enabled tab until regeneration starts. Then switch between **Initial Transcript** and **Regenerated Transcript** at any time. Initial stays exportable during generation. Regenerated export becomes available when every section is ready. Outputs are `initial.mp4` and `regenerated.mp4`, so both versions are kept.

Transcript generation aims for about 90% of the source syllable count and checks an approximate English syllable budget before review. This estimates spoken length; it cannot guarantee voice duration. Voice generation preserves the reviewed wording and permits up to 10% speed-up. If a section still runs too long, shorten its text and retry; it is not automatically rewritten or synthesized again. Failed sections do not replace the original or silently fall back during export.

Existing projects retain the legacy editor and `final.mp4` export behavior described in `docs/PRD/PRD-lightdub.md`; newly recorded or imported projects use the workflow above.

## Python setup

lightdub runs local speech models (faster-whisper for transcription, Chatterbox for voice cloning) through a Python worker in `python/`. The Python environment also supplies native PortAudio capture and streaming playback, including when using cloud speech providers. Set it up once with:

```sh
python/setup.sh
```

The script is safe to re-run. It:

1. Creates a Python 3.11 virtualenv at `python/.venv` (skipped if it already exists).
2. Installs `python/requirements.txt` into it.
3. Downloads the RNNoise model to `python/models/bd.rnnn`, used by ffmpeg's `arnndn` filter when "Reduce background noise" is on (skipped if already present).

Prerequisites:

- [`uv`](https://docs.astral.sh/uv/), which creates the venv and installs packages.
- `curl`, for the noise model download.
- `ffmpeg` 7.0 or newer on your `PATH` (or in `/opt/homebrew/bin`, `/usr/local/bin`, or `/usr/bin`).

The app looks for the interpreter at `python/.venv/bin/python`. If the venv is missing it reports that local models are not installed and tells you to run `setup.sh`. Without the RNNoise model, noise reduction falls back to a basic filter.

## Claude

Optional transcript regeneration goes through [Claude Code](https://claude.com/claude-code) by default, so no API key is needed. Install it and run `claude` once to log in. The app finds the CLI at `~/.local/bin/claude`, `/opt/homebrew/bin/claude`, or `/usr/local/bin/claude`. Initial cleanup does not require Claude. The Anthropic API remains an alternative in Settings.

## Voice generation

Saved voices: after **Generate Voice** has run once, name the voice under **Step 3** and choose **Save voice**. In any new project, pick it from the **Voice** menu before generating; the menu locks once a section has audio. A saved voice is its reference clip (`<config dir>/lightdub/voices/<name>/`), plus the ElevenLabs voice id when there is one, so ElevenLabs reuses the existing voice instead of creating another. Deleting a saved voice does not delete it from your ElevenLabs account.

Regeneration uses bounded background workers. ElevenLabs processes two sections at a time by default; set `LIGHTDUB_TTS_CONCURRENCY` in the app's launch environment to override this (1–4). Use 1 when sharing an account with other workloads or encountering concurrency limits. Local speech processes one section at a time. Voice preparation overlaps rewriting; long rewrites use bounded batches with at most two concurrent requests.

When a section's voice is shorter than its video interval, the spare time is not left at the end. Lightdub scores screen movement at 10 samples per second of video (0 means nothing changed, 100 means heavy change; new imports measure it, and existing projects measure it on their next **Generate Voice**). It then splits the narration at its natural pauses and places the added silence over the stillest stretches, so speech lines up with what is moving. If movement is unknown or equal everywhere, narration starts at the beginning of the section as before.

Each section is fitted and saved independently. Playback reads small disk-backed audio buffers and follows the audio device clock, rather than rebuilding a whole recording-sized WAV on every seek. Exports stream from the same audio timeline and copy the unchanged video stream. Console timing messages report time to first ready section and total generation time; actual speech quality and latency depend on the chosen provider and hardware.

## Verification

```sh
cargo test --offline
cargo clippy --offline --all-targets -- -D warnings
python/.venv/bin/python -m unittest discover -s python -p 'test_play_audio.py'
```

Real-provider and recording tests are opt-in (`--ignored`). The real-speech denoise check skips if macOS `say` cannot produce a usable audio fixture. Section integration tests use controlled voice providers and real FFmpeg to check early readiness, fitting, resume, cancellation, both exports, and bounded reads on 10/20/40-minute timelines.
# lightdub
