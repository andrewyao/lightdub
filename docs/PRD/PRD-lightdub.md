# PRD: lightdub — Record, Fix, and Re-voice Screen Recordings

> Compatibility note (2026-10-16): this document describes the legacy workflow retained for existing projects. Newly recorded/imported projects use the Initial / Regenerated section workflow documented in the repository README: filler muting without cuts, optional professional rewriting, progressive section playback, word-count completion, and separate exports.

**Status:** Reverse-engineered from the shipped product
**Scope:** The whole Mac app: setting it up, getting a narrated screen recording in (record, import, or reopen), automatic review of what was said, editing the result in two modes, previewing it, and exporting the finished video. Excludes installation of the product itself and the internals of the speech, voice, and writing services it connects to.
**Last updated:** 2026-10-13

---

## 1. Overview

**lightdub** lets someone record their screen while talking, then fix the narration without re-recording. It listens to what was said, finds the filler sounds, stutters, and false starts, and produces a cleaned-up video — either by cutting those moments out of the real recording, or by replacing the spoken track with a polished script read aloud in a clone of the speaker's own voice.

The core journey:

```
                                  ┌─→ Original + Fixes ──┐
Record / Import ──→ Automatic ────┤                      ├──→ Preview ──→ Export ──→ Finished video
(or Open a saved    review        └─→ Fully Regenerated ─┘      ▲
 project)                                                       └── edit, re-preview, repeat
```

### The two edit modes

Every analyzed recording can be edited two ways, and the user can switch between them at any time without losing either.

| | **Original + Fixes** | **Fully Regenerated** |
|---|---|---|
| What the viewer hears | The user's real recording, with fillers and stutters cut out and, where the user chooses, a few sentences replaced by a cloned-voice version | One cohesive narration, written by Claude from the whole transcript and spoken entirely in the cloned voice |
| What happens to the picture | Cut together with the audio, so audio and video stay in sync | Left whole and untouched |
| Where Claude's work is | Sentence-by-sentence suggestions, applied automatically only when they remove nothing but filler | One rewrite of the entire transcript |
| Cost / effort | Light; most of the recording stays the user's real voice | Heavier; every word is re-spoken |
| User control | Approve or reject each fix, edit each sentence | Edit the full script as text |

### Services the product relies on

The user chooses these in Settings; the choice is made once for all recordings.

| Need | Option A (default) | Option B |
|---|---|---|
| Transcription and voice cloning | **On this Mac** — free and private | **ElevenLabs** — cloud, needs an API key and a plan that allows instant voice cloning |
| Rewriting text | **Claude Code login** — uses the user's existing Claude Code sign-in, no key | **Anthropic API** — pay per use, needs an API key and a model name |

---

## 2. Setup and settings

### 2.1 Goal
Let the user pick which services power the product and confirm everything needed is in place before they record.

### 2.2 The settings screen
1. **Voice and transcript:** choose *On this Mac* or *ElevenLabs*. Choosing ElevenLabs reveals an API key field. If *On this Mac* is chosen but its components aren't installed, a red message says what to run to install them.
2. **Rewrites:** choose *Claude Code login* or *Anthropic API*. Choosing the API reveals an API key field and a model field.
3. **Audio:** a *Reduce background noise* switch (on by default) that cleans hiss, hum, and room noise. A note appears if the stronger noise-removal add-on isn't installed, saying that basic reduction is used until it is.
4. A note that API keys can also be supplied through the `ELEVENLABS_API_KEY` and `ANTHROPIC_API_KEY` environment variables; when set, they take priority over saved keys.
5. **Save** stores the choices and returns to the previous screen. **Back** returns without saving.

### 2.3 Readiness
- The start screen shows a row summarizing the chosen services (for example "Local voice + Claude CLI") with a green **Ready** or red **Set up** pill. Selecting the row opens Settings.
- Settings opens automatically at launch when a chosen service is missing its API key.
- "Ready" requires: an API key for each cloud service chosen, and, if *On this Mac* is chosen, its components being installed.
- Saved keys are kept in a settings file readable only by the user.

### 2.4 Requirements
- R-A1: The product ships with free, keyless defaults (on-device speech, Claude Code login, noise reduction on); no key is needed to start.
- R-A2: Recording cannot start until the chosen services are ready; the start screen says "Finish setting up your voice and rewrites first."
- R-A3: Choosing a cloud service without entering its key leaves the product in the "Set up" state.
- R-A4: Environment-variable keys override saved keys.
- R-A5: Settings from before the service choices existed still load, defaulting to the free options with noise reduction on.

---

## 3. Getting a video in

### 3.1 Goal
Let the user bring in the narrated screen video to fix: by recording one, importing one, or reopening earlier work.

### 3.2 The start screen
A card with three tabs — **Record**, **Import**, **Open** — a Settings button, the screen and microphone pickers, the services row, and a **Start recording** button.

### 3.3 Recording
1. The screen picker lists each display; with one display it reads "Full screen", with several it reads "Full screen - <display name>". The user can switch displays.
2. The microphone picker lists input devices with an **On/Off** pill. A real microphone is pre-selected: one whose name says "microphone" is preferred, and virtual devices (Zoom, Teams, BlackHole, Loopback, aggregate, "virtual", Soundflower) are skipped so the recording isn't silent. The user's choice is kept when devices are refreshed.
3. **Refresh devices** re-reads the lists. If no screen or microphone is found, a note asks the user to allow screen and microphone access in System Settings and refresh.
4. **Start recording** is enabled only when the services are ready and at least one screen and one microphone exist.
5. While recording, the card shows an elapsed timer (m:ss) and "Recording your screen and microphone". The mouse cursor is captured.
6. **Stop and process** ends the recording and begins analysis (section 4). If the recording stops on its own (for example a failure), it is treated the same as stopping.
7. If the recording can't be completed, an error explains what failed (screen, microphone, or joining the two) and the user returns to the start screen.

### 3.4 Live transcription while recording
- When the microphone is captured separately from the screen, the speech is transcribed *during* the recording, in pieces ending at natural pauses, so little is left to do when the user stops. The two tracks are lined up to the same clock so words match the picture.
- If live transcription fails or finds nothing, the product silently falls back to transcribing the finished recording after the user stops.
- Not every machine can capture the microphone separately; there, the whole recording is transcribed after stopping.

### 3.5 Importing
- **Import** opens a file picker for `.mp4`, `.mov`, or `.m4v` videos. The chosen file is copied into a new project; the original is untouched. Analysis starts immediately.
- Import is not blocked by the setup check; if the services aren't ready, analysis fails with an error on the start screen.

### 3.6 Opening saved work
- **Open** opens a folder picker (starting in the product's own folder under Movies) and loads the chosen project straight into the editor. A folder that isn't a saved project shows an error.
- A project folder can also be named when launching the app to open it directly in the editor.
- Projects saved by earlier versions of the product still open, as Original + Fixes.

### 3.7 Where work is stored
Each recording or import becomes its own project folder, named for when it was made, inside a "lightdub" folder in the user's Movies folder. Everything about the project — transcript, edits, the cloned voice reference, generated audio, and the exported video — lives there.

### 3.8 Requirements
- R-B1: Recording captures the chosen display and microphone together, keeping audio and picture in sync.
- R-B2: A virtual audio device is never pre-selected when a real one exists.
- R-B3: Displays larger than 4096×2304 are scaled down to fit.
- R-B4: Importing never modifies the original file.
- R-B5: Failure of live transcription never fails the recording; the user still gets a transcript.
- R-B6: Open rejects folders that aren't saved projects with an explanatory error.

---

## 4. Automatic review (analysis)

### 4.1 Goal
Turn a raw recording into a reviewable project: a timed transcript, a list of sentences with suggested fixes, and a cloned voice ready to speak.

### 4.2 What the user sees
A full-screen progress card with a spinner, the current step, and "This can take a minute." The steps appear in order:

1. For a recording that was transcribed live, "Finishing the transcript" (waiting for the last piece of speech); otherwise "Starting".
2. "Cleaning up the audio" (noise reduction on) or "Extracting audio".
3. "Transcribing" — only when the recording wasn't already transcribed live.
4. "Finding sentences to fix and cloning your voice" (or just "Finding sentences to fix" when the voice already exists).

On success the user lands in the editor (section 5). On failure an error is shown on the start screen.

### 4.3 Sentences
The transcript is cut into sentences wherever:
- a word ends with a period, question mark, or exclamation mark; or
- the speaker pauses for more than about 0.8 seconds; or
- a long run of speech (about 4 seconds or more) reaches a comma, semicolon, or colon — but never in the middle of a stutter ("the, the") or right before a filler.

Each sentence keeps its start and end times and the timing of each word. The on-device transcriber is tuned to keep fillers ("um", "uh") rather than dropping them, and it also pinpoints where each word truly sits in the sound, so later cuts land on the actual filler.

### 4.4 Filler words
The product treats these as filler sounds: *um, umm, uh, uhh, uhm, ah, er, erm, hmm, mm, mmm, eh* — ignoring case and punctuation. Real words that merely resemble them ("umbrella", "uh-huh") are never treated as fillers.

### 4.5 Claude's review
Claude reads every sentence and decides which need fixing. It is told to be conservative and may remove only:
1. filler sounds,
2. an accidental repeat (one copy of "the the"),
3. a cut-off word fragment ("th-").

It must not reword, summarize, reorder, fix grammar, or remove real words — including casual ones such as "so", "okay", "like", "you know", "I mean", "actually", "let's see", asides, and jokes. When in doubt it leaves the sentence alone. Each sentence it changes comes with a short reason.

### 4.6 What gets applied without asking
- A fix that removes **only** fillers, stutters, and fragments is **approved automatically**.
- A fix that would drop any real word is **not** applied. It is kept as a suggestion, its reason is annotated "(needs your OK: drops N real word(s))", and it waits for the user.
- A suggestion with an empty rewrite is ignored.

### 4.7 Voice cloning
- While Claude reviews, the product clones the speaker's voice from the recording itself.
- The sample is built from sentences with no filler, stutter, or fragment and at least four words, up to about two and a half minutes. If less than about 30 seconds of such speech exists, it uses the first two and a half minutes of the recording instead.
- A cloning failure does not fail analysis; cloning is retried when a voice is first needed, and any error is reported then.
- The voice belongs to the project and is reused for every later generation.

### 4.8 Speaking pace
The product measures the speaker's typical pace from clean, reasonably long sentences (defaulting to about 2.6 words per second, bounded between 2 and 3.5). This pace sets word budgets for rewrites so spoken replacements are expected to take about 90% of the time available.

### 4.9 Requirements
- R-C1: A recording with no detectable speech fails analysis with "no speech found in the recording."
- R-C2: Sentence boundaries follow the rules in 4.3.
- R-C3: Only fillers, stutters, and cut-off fragments may be removed by an automatically approved fix.
- R-C4: Any fix that drops real words is never applied until the user approves it.
- R-C5: Analysis always starts the editor in Original + Fixes mode.
- R-C6: Voice cloning happens at most once per project and is shared by both edit modes.
- R-C7: Noise reduction, when on, applies to the audio used both for analysis and for the exported video, and the "Original" audio in the editor is this cleaned audio.

---

## 5. The editor

### 5.1 Goal
Let the user review what was found, adjust it, hear the result, and decide what to export.

### 5.2 Layout
- **Header:** a back arrow ("Back to a new recording"), the title "Editing <project name>", a note "Edits are saved automatically", **Settings**, and **Export video**. Below it, two tabs: **Original + Fixes** and **Fully Regenerated**. Hovering each tab explains it; before a narration exists, the Fully Regenerated tooltip warns that it "costs more than light fixes."
- **Left:** the video with a play/pause button, −5 / +5 second buttons, the current time and edited length, and an **Audio** switch between *With fixes* and *Original*.
- **Right:** the transcript (or, in Fully Regenerated, the narration editor).
- **Bottom:** the timeline (section 7).
- A dismissible blue hint at the top of the transcript explains the current mode: in Original + Fixes, how many sentences Claude flagged and how many are waiting for approval; in Fully Regenerated, what the narration is.
- Any error appears as a dismissible red banner above the transcript.

### 5.3 Leaving the editor
The back arrow returns to the start screen for a new recording. Work is already saved and can be reopened with **Open**.

### 5.4 Requirements
- R-D1: Every edit (approving a fix, editing text, toggling fillers, switching mode) is saved automatically.
- R-D2: The audio switch changes only what is heard and drawn; it never changes the project.
- R-D3: Switching modes keeps both versions intact; nothing from the other mode is lost.

---

## 6. Mode 1: Original + Fixes

### 6.1 Goal
Keep the user's real voice and real recording, removing only what's clearly a slip, and re-voicing a sentence only when the user wants wording changed.

### 6.2 The transcript
The transcript flows as paragraphs (a new paragraph starts after a pause of about 1.2 seconds or after roughly 360 characters), each with a clickable timestamp in the margin. Words are shown as the edit will leave them:

| Look | Meaning |
|---|---|
| Plain | Kept as spoken |
| Grey, struck through | Cut from the video (a removed filler, stutter, fragment, or word the user deleted) |
| Blue on light blue | New words, to be spoken by the cloned voice |
| Amber underline | A suggested fix that is waiting for the user's approval |
| Yellow background | The selected sentence |
| Orange highlight | The word being spoken at the playhead |

During playback the transcript scrolls to follow the current paragraph.

### 6.3 Selecting a sentence
Clicking any word seeks to that word, selects its sentence, and starts playback from there. Clicking a timestamp seeks without selecting. Selecting opens a card under the paragraph.

### 6.4 The sentence card
Titled "Claude's version", it shows Claude's reason in italics and an editable text box holding the proposed rewrite, plus an **Apply this fix** checkbox and a one-line consequence:

| What the text now does | Consequence shown |
|---|---|
| Only removes words | "Cuts N words (X.Xs) from the video. Your own voice is kept." |
| Changes nothing | "Cuts N filler words" or "No change" |
| Adds or changes words | "Re-spoken in your voice: N words, X.Xs slot", plus the voice status below |

If Claude found nothing to fix, the card says so (and how many fillers will be cut), and offers **Write a replacement**, which copies the original sentence into the box and approves it so the user can edit it.

The user is free to edit the text. Removing words makes it a **cut**; adding or changing words makes it **re-spoken**. A fix only takes effect while **Apply this fix** is checked.

### 6.5 Voice status for a re-spoken sentence
| Status | Meaning |
|---|---|
| "voice not generated yet" (amber) | Not yet spoken |
| "voice ready (X.Xs[, sped up N.NNx])" (green) | Spoken and up to date |
| "edited, generate voice again" (amber) | Text changed since it was spoken |
| "keeping original: <reason>" (red) | Voice couldn't be produced; the original audio plays for that sentence |

### 6.6 Remove fillers
A **Remove fillers** checkbox (on by default, saved per project) cuts filler sounds from **every** sentence that isn't re-spoken, whether or not Claude flagged it. It does not appear in Fully Regenerated mode.

### 6.7 Generating voice for fixes
- **Generate voice for fixes** is enabled only when at least one re-spoken sentence exists. The summary beside it reads "N of M fixes approved".
- Generation runs on a full-screen progress card ("Speaking sentence n of m"). The editor isn't usable until it finishes.
- For each re-spoken sentence the product:
  1. speaks the new text in the cloned voice, with the neighbouring sentences as context so delivery flows;
  2. trims dead air at both ends;
  3. checks it against the length of the original sentence;
  4. if it is too long, speeds it up by at most 10%;
  5. if still too long, asks Claude to shorten the text, up to two times, **replacing the user's text** with the shortened version;
  6. if it still doesn't fit, keeps the original audio and shows "replacement (X.Xs) would not fit the Y.Ys slot."
- One sentence failing never stops the others; its status shows the reason.
- A spoken sentence replaces the original over that sentence's stretch of the recording, widened slightly over any sound just outside it (word tails and onsets) but never past halfway to a neighbouring sentence. It is matched to the loudness of the recording around it and faded in and out so the join never clicks.
- When a spoken replacement is shorter than the original sentence, the unused time is **cut** from the video rather than padded with silence.

### 6.8 How cuts are made
- Each run of removed words is cut along with the pause just before it. Cuts follow the actual sound in the recording where possible, so a filler is removed whole and neighbouring words are never clipped; when the sound can't be found reliably, the transcript's own timing is used.
- Audio and picture are cut identically, aligned to video frames, so they never drift apart. Short fades at each join prevent clicks.
- Touching or overlapping cuts merge into one.

### 6.9 Requirements
- R-D4: A sentence is edited only when it is approved and its text differs from the original.
- R-D5: Edits that only remove words never use the cloned voice; the speaker's real audio is kept.
- R-D6: A suggestion that removes real words never changes the video until the user approves it.
- R-D7: Editing the text of a sentence whose voice was generated marks that voice out of date.
- R-D8: Remove fillers cuts fillers from every sentence not currently re-spoken; it never cuts words that merely look like fillers.
- R-D9: If a re-spoken sentence's voice can't be produced, its original audio plays and only its fillers are cut, not the words its rewrite would have dropped.
- R-D10: A spoken replacement never plays longer than the time its sentence occupied; too-long replacements are sped up by at most 10% or shortened by Claude at most twice.
- R-D11: A re-spoken sentence that is shorter than its slot gives up the unused time rather than leaving a gap.

---

## 7. Preview and timeline

### 7.1 Goal
Let the user watch and listen to exactly what an export would produce, and navigate by sentence or by time.

### 7.2 Playback
- The video plays with the edited audio; cuts are skipped seamlessly, and the clock shows time in the *edited* video (for example "0:42 / 1:58").
- **Audio: With fixes** plays the edited result; **Original** plays the whole recording uncut with its (noise-reduced) audio.
- Playback can be restarted at any point by clicking the video timeline, a word, or the −5 / +5 buttons. Changing the audio switch or any edit that alters the cuts while playing continues from the same moment.
- The preview picture is shown at reduced size (up to 960 pixels wide) and 15 frames per second; the export is full quality.

### 7.3 The timeline
- It represents the **edited** video: only the kept parts, laid end to end as blocks, with a time ruler. Nothing is shown for cut stretches.
- A waveform is drawn across the blocks (toggle: **Show / Hide waveform**), blue for "Your voice" and amber for "Re-voiced", reflecting what "With fixes" will actually play.
- Re-voiced stretches get an amber background; the selected sentence is highlighted yellow.
- A label shows "Trimmed X.Xs" when cuts are in effect, or "Showing the original recording" in Original audio.
- Clicking seeks and selects the sentence there; dragging scrubs and seeks on release. The red playhead follows playback.
- In Fully Regenerated mode the timeline spans the whole video.

### 7.4 Requirements
- R-F1: Preview and export play the same edit.
- R-F2: The timeline and clock show the edited length, not the original length.
- R-F3: The waveform updates when spoken audio is created or changes.
- R-F4: Cut moments are never played in "With fixes".

---

## 8. Mode 2: Fully Regenerated

### 8.1 Goal
Replace the spoken track with one clean, cohesive narration in the speaker's own voice, over the untouched picture.

### 8.2 Entering the mode
1. The first time the user selects **Fully Regenerated**, Claude is asked to rewrite the whole transcript. A progress card shows "Rewriting the transcript".
2. Claude is told to remove fillers, stutters, false starts, restarts, and rambling; it may merge, split, reorder, and tighten sentences into a single script with a beginning, middle, and end; fix grammar; keep the meaning, technical terms, first person, and a casual, friendly tone; **not add information the speaker didn't say**; and stay within a word limit sized so the narration should take about 90% of the video's length. It returns plain paragraphs only.
3. An empty reply fails with "Claude returned an empty narration."
4. The result is saved with the project. Switching between the two modes afterwards is instant and makes no further Claude request.

### 8.3 The narration editor
- Replaces the transcript. A heading "Regenerated narration" with a word count sits above a large editable text box; below it, a status line.
- A collapsible **What you said** shows the original transcript for reference.
- The text box is locked while voice is being generated.

| Status line | Meaning |
|---|---|
| "voice not generated yet" (amber) | Not yet spoken; the header also says "Voice not generated yet. Press Generate full voice to hear this version." |
| "voice ready (X.Xs of the video's Y.Ys[, sped up N.NNx])" (green) | Spoken and up to date |
| "edited, generate voice again" (amber) | The text changed after it was spoken |
| "keeping the original audio: <reason>. Shorten the text and generate again." (red) | The narration couldn't be made to fit |

### 8.4 Generating the full voice
- **Generate full voice** (enabled when the narration isn't currently spoken) speaks the whole narration in the cloned voice. The editor stays open and playable while it runs; the button itself shows the live step ("Speaking part n of m", "Shortening the narration to fit"), and **Export**, the mode tabs, and the text box are disabled until it finishes.
- A long narration is spoken in several parts, a few sentences at a time with the surrounding text as context so it reads as one flow, then joined with short pauses.
- The narration is fitted to the **length of the video**: if it runs longer, it's sped up by at most 10%; if it's still too long, Claude shortens it (replacing the text), up to two times; if it still doesn't fit, the status turns red and the original audio is kept.
- When the voice is ready, playback restarts from where it was if the user was already playing; otherwise it starts from the beginning automatically.
- The spoken narration is matched to the original recording's overall loudness. If it is shorter than the video, the rest is silent.
- Until a voice exists, "With fixes" is silent: there is no original audio to fall back on.

### 8.5 Requirements
- R-E1: Fully Regenerated never cuts or alters the picture; the full video length is kept.
- R-E2: The narration may add no information the speaker didn't say.
- R-E3: Editing the narration text always marks its voice out of date.
- R-E4: The narration can never be longer than the video once spoken (speed-up ≤ 10%, otherwise shortened or rejected).
- R-E5: Selecting Fully Regenerated for the first time is the only action that asks Claude for a whole-transcript rewrite.
- R-E6: Original + Fixes edits are preserved untouched while in Fully Regenerated mode.

---

## 9. Export

### 9.1 Goal
Produce the finished video.

### 9.2 Flow
1. **Export video** is enabled when there is something to export — at least one approved fix in Original + Fixes, or a narration in Fully Regenerated — and no voice generation is running.
2. The product first speaks any voice that is still missing, then shows "Rendering video".
3. The picture is kept unaltered when nothing is cut; when there are cuts, it is rebuilt at high quality from the kept parts. The audio is the edited track.
4. On success, a "Your video is ready" card shows where the video was saved and offers **Reveal in Finder**, **Back to editing**, and **New recording**.
5. The exported video is stored in the project folder; exporting again replaces it.

### 9.3 Requirements
- R-G1: Export never starts voice work that is already up to date.
- R-G2: The exported video matches the preview in both modes.

---

## 10. Cross-cutting product rules
- **Progress feedback:** long operations show a named step ("Speaking sentence 3 of 7", "Rendering video") rather than a bare spinner.
- **Errors:** every failure shows a plain-language message in a dismissible red banner, including what to install or sign into when a required service is missing — for example, that the Claude Code command-line tool wasn't found, or that the on-device components aren't installed.
- **Never overwrites the original:** the user's recording or imported file is never modified; edits are applied only when producing the preview and the export.
- **Autosave:** every change is saved as it is made.
- **Trust the speaker's words:** the product never removes real words without the user's explicit approval in Original + Fixes mode.
- **What leaves the computer:** with *On this Mac*, audio stays on the computer; only transcript text goes to Claude (through the user's Claude Code login or the Anthropic API). With ElevenLabs, the recording's audio, the voice sample, and the text to speak are also sent to ElevenLabs.
- **Platform:** the app is a macOS desktop app; capture, playback, and "Reveal in Finder" are Mac-specific.

## 11. Known limitations & gaps
- **A failed rewrite, voice generation, or export sends the user back to the start screen.** The in-memory editor is lost; the saved project must be reopened with **Open** to continue. Edits are not lost, because they were saved.
- **A failed analysis can't be reopened.** If processing a fresh recording fails (for example Claude isn't reachable), the recording stays on disk but isn't a project yet, so **Open** rejects it; the user must **Import** the video file again.
- **Export is unavailable with nothing approved.** In Original + Fixes, if Claude finds nothing to fix and the user approves nothing, **Export video** stays disabled even though Remove fillers could still cut fillers.
- **Voice generation blocks editing in Original + Fixes** (full-screen progress), while in Fully Regenerated the editor stays open. The two modes behave inconsistently.
- **Silent fallback on export.** If the narration can't be made to fit the video, export proceeds with the original audio; the finished-video card doesn't mention this.
- **Claude's shortening overwrites the user's text.** When a sentence or narration is too long, the shortened version replaces what the user wrote, and the previous wording isn't kept.
- **Settings "Back" doesn't discard.** Choices changed and then abandoned with **Back** (instead of **Save**) remain in effect for the rest of the session but aren't saved.
- **The voice is always cloned from the recording itself.** There is no way to pick a different voice, re-clone, or delete a cloned voice. Voices cloned in ElevenLabs are never removed from the user's account by the product.
- **No undo or cancel.** Edits can't be undone, and running operations (analysis, generation, export) can't be cancelled.
- **Capture is limited:** whole displays only (no window or region), microphone only (no system audio), no pause/resume, and a single recording per project. Machines that can't capture the microphone separately get no live transcription, and their microphone audio may contain small gaps.
- **English only for on-device transcription,** and the filler-word list is English.
- **Preview fidelity is reduced** (smaller, lower frame rate) compared with the export.
- **Projects can't be renamed or deleted inside the app,** and the Original + Fixes sentences can't be re-split or merged.
