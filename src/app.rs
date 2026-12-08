use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::capture::{self, Captured, Devices, Recorder};
use crate::config::{Config, RewriterKind, SpeechKind};
use crate::kit::{self, Glyph, Trailing};
use crate::live::{LiveTranscriber, Tuning};
use crate::local::Local;
use crate::pipeline;
use crate::project::{EditMode, Project};
use crate::providers;
use crate::review::{Cmd, Review};
use crate::transcript::Word;
use crate::{sections, project::SectionStatus};
use std::sync::atomic::{AtomicBool, Ordering};

enum SectionMsg { Update(sections::Event), Done(Result<(), String>) }

enum Msg {
    Progress(String),
    Analyzed(Result<Project, String>),
    Generated(Result<Project, String>),
    Exported(Result<(Project, PathBuf), String>),
}

/// Progress from a narration being generated while the editor stays open and playable.
enum NarrationMsg {
    Progress(String),
    Update(pipeline::Update),
    Done(Result<(), String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Picker {
    Screen,
    Mic,
}

/// The window as it was before it collapsed into the recording panel.
struct WindowRestore {
    size: egui::Vec2,
    pos: Option<egui::Pos2>,
}

const PANEL_SIZE: egui::Vec2 = egui::vec2(156.0, 48.0);
/// Flush with the top edge of the screen, over the macOS menu bar.
const PANEL_TOP: f32 = 0.0;

fn panel_position(monitor: egui::Vec2) -> egui::Pos2 {
    egui::pos2(((monitor.x - PANEL_SIZE.x) / 2.0).max(0.0), PANEL_TOP)
}

enum Screen {
    Record,
    Working,
    Review,
    Done(PathBuf),
}

/// A recording that was transcribed while it was being made.
struct Recorded {
    live: Option<LiveTranscriber>,
    captured: Captured,
}

impl Recorded {
    /// The finished transcript, or None to transcribe the recording from scratch instead.
    fn words(self) -> Option<Vec<Word>> {
        let words = self.live.and_then(|live| match live.finish(self.captured.audio_offset) {
            Ok(words) => Some(words),
            Err(e) => {
                eprintln!("live transcription failed, transcribing the recording instead: {e:#}");
                None
            }
        });
        if let Some(mic) = &self.captured.mic_wav {
            let _ = std::fs::remove_file(mic);
        }
        words.filter(|w| !w.is_empty())
    }
}

pub struct App {
    cfg: Config,
    local: Arc<Local>,
    show_settings: bool,
    devices: Devices,
    screen_sel: usize,
    mic_sel: usize,
    recorder: Option<(Recorder, Instant)>,
    restore: Option<WindowRestore>,
    live: Option<LiveTranscriber>,
    screen: Screen,
    project: Option<Project>,
    worker: Option<Receiver<Msg>>,
    narration: Option<Receiver<NarrationMsg>>,
    narration_played: bool,
    section_rx: Option<Receiver<(PathBuf, u64, SectionMsg)>>,
    section_cancel: Option<Arc<AtomicBool>>,
    section_run: u64,
    section_queue: Vec<usize>,
    progress: String,
    error: Option<String>,
    review: Option<Review>,
    picker: Option<Picker>,
    shot: Option<Shot>,
}

/// Dev hook: `LIGHTDUB_SCREENSHOT=out.ppm [LIGHTDUB_SEEK=secs]` saves one frame and exits.
struct Shot {
    path: PathBuf,
    seek: Option<f64>,
    play: bool,
    at: u32,
    frames: u32,
}

fn write_ppm(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
    let mut bytes = format!("P6\n{} {}\n255\n", image.size[0], image.size[1]).into_bytes();
    bytes.extend(image.pixels.iter().flat_map(|c| [c.r(), c.g(), c.b()]));
    std::fs::write(path, bytes)
}

fn movies_dir() -> PathBuf {
    dirs::video_dir().unwrap_or_else(|| PathBuf::from(".")).join("lightdub")
}

fn new_project_dir() -> std::io::Result<PathBuf> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dir = movies_dir().join(format!("rec-{secs}"));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, open: Option<PathBuf>) -> Self {
        crate::review::apply_theme(&cc.egui_ctx);
        let cfg = Config::load();
        let mut app = Self {
            show_settings: cfg.speech == SpeechKind::ElevenLabs && cfg.elevenlabs_api_key.trim().is_empty(),
            cfg,
            local: Arc::new(Local::new()),
            devices: Devices::default(),
            screen_sel: 0,
            mic_sel: 0,
            recorder: None,
            restore: None,
            live: None,
            screen: Screen::Record,
            project: None,
            worker: None,
            narration: None,
            narration_played: false,
            section_rx: None,
            section_cancel: None,
            section_run: 0,
            section_queue: Vec::new(),
            progress: String::new(),
            error: None,
            review: None,
            picker: None,
            shot: std::env::var_os("LIGHTDUB_SCREENSHOT").map(|path| Shot {
                path: PathBuf::from(path),
                seek: std::env::var("LIGHTDUB_SEEK").ok().and_then(|s| s.parse().ok()),
                play: std::env::var_os("LIGHTDUB_PLAY").is_some(),
                at: std::env::var("LIGHTDUB_SHOT_FRAME").ok().and_then(|s| s.parse().ok()).unwrap_or(40),
                frames: 0,
            }),
        };
        app.refresh_devices();
        app.show_settings |= std::env::var("LIGHTDUB_SHOW").is_ok_and(|v| v == "settings");
        if let Some(dir) = open {
            match Project::load(&dir) {
                Ok(project) => {
                    app.project = Some(project);
                    app.screen = Screen::Review;
                    app.show_settings = false;
                }
                Err(e) => app.error = Some(format!("{e:#}")),
            }
        }
        app
    }

    fn refresh_devices(&mut self) {
        match capture::list_devices() {
            Ok(d) => {
                // Keep the user's microphone across refreshes; otherwise pick a real one.
                let chosen = self.devices.mics.get(self.mic_sel).map(|m| m.name.clone());
                self.mic_sel = chosen
                    .and_then(|name| d.mics.iter().position(|m| m.name == name))
                    .unwrap_or_else(|| capture::default_mic(&d.mics));
                self.screen_sel = self.screen_sel.min(d.screens.len().saturating_sub(1));
                self.devices = d;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn spawn<F>(&mut self, label: &str, work: F)
    where
        F: FnOnce(&dyn Fn(&str)) -> Msg + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let ptx = tx.clone();
        std::thread::spawn(move || {
            let progress = |m: &str| {
                let _ = ptx.send(Msg::Progress(m.to_string()));
            };
            let _ = tx.send(work(&progress));
        });
        if let Some(review) = &mut self.review {
            review.pause();
        }
        self.worker = Some(rx);
        self.progress = label.to_string();
        self.screen = Screen::Working;
        self.error = None;
    }

    fn start_analyze(&mut self, mut project: Project, recorded: Option<Recorded>) {
        let (cfg, local) = (self.cfg.clone(), self.local.clone());
        self.spawn("Starting", move |progress| {
            let run = || -> anyhow::Result<()> {
                if project.workflow > 0 {
                    let stt = providers::transcriber(&cfg, &local)?;
                    let words = recorded.and_then(Recorded::words);
                    return pipeline::analyze_initial(&mut project, words, &*stt, cfg.denoise, progress);
                }
                let s = providers::build(&cfg, &local)?;
                if let Some(recorded) = &recorded {
                    progress(if recorded.live.is_some() { "Finishing the transcript" } else { "Starting" });
                }
                match recorded.and_then(Recorded::words) {
                    Some(words) => pipeline::analyze_transcribed(&mut project, words, &*s.voice, &*s.rewriter, cfg.denoise, progress),
                    None => pipeline::analyze(&mut project, &*s.stt, &*s.voice, &*s.rewriter, cfg.denoise, progress),
                }
            };
            Msg::Analyzed(run().map(|_| project).map_err(|e| format!("{e:#}")))
        });
    }

    fn start_sections(&mut self, selected: Option<usize>) {
        if self.section_rx.is_some() {
            if let Some(id) = selected && !self.section_queue.contains(&id) { self.section_queue.push(id); }
            return;
        }
        let Some(project) = &mut self.project else { return };
        let problems = self.cfg.problems();
        if !problems.is_empty() { self.error = Some(problems.join("; ")); return; }
        let creating = project.sections.is_empty();
        if creating { project.mode = EditMode::Full; }
        if let Err(e) = project.save() { self.error = Some(format!("{e:#}")); return; }
        let project = project.clone();
        let (cfg, local) = (self.cfg.clone(), self.local.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        self.section_cancel = Some(cancel.clone());
        self.section_run += 1;
        let run = self.section_run;
        let (tx,rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut project = project;
            let dir = project.dir.clone();
            let emit = |event| { let _ = tx.send((dir.clone(),run,SectionMsg::Update(event))); };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> anyhow::Result<()> {
                let services = providers::build(&cfg,&local)?;
                if creating {
                    emit(sections::Event::Progress("Rewriting your transcript…".into()));
                    let script = sections::rewrite(&project, &*services.rewriter, &cancel)?;
                    emit(sections::Event::Script(script));
                    Ok(())
                } else {
                    if project.motion.is_empty() {
                        emit(sections::Event::Progress("Measuring screen movement…".into()));
                        project.motion = crate::motion::analyze(&project.video())?;
                        emit(sections::Event::Motion(project.motion.clone()));
                    }
                    sections::run(&project, selected, &*services.voice, &*services.rewriter, &cancel, &emit)
                }
            })).unwrap_or_else(|_| Err(anyhow::anyhow!("generation worker crashed")));
            let result = if cancel.load(Ordering::Relaxed) { Ok(()) } else { result.map_err(|e| format!("{e:#}")) };
            let _ = tx.send((dir,run,SectionMsg::Done(result)));
        });
        self.section_rx = Some(rx);
        self.error = None;
        if let Some(review) = &mut self.review { if creating { review.pause(); } review.generating = Some("Preparing regeneration".into()); }
    }

    fn cancel_sections(&mut self) {
        if let Some(cancel) = &self.section_cancel { cancel.store(true, Ordering::Relaxed); }
        self.section_queue.clear();
        if let Some(review) = &mut self.review { review.generating = Some("Stopping after in-flight requests".into()); }
    }

    fn poll_sections(&mut self) {
        let Some(rx) = &self.section_rx else { return };
        let mut finished = false;
        let mut changed = false;
        while let Ok((dir,run,message)) = rx.try_recv() {
            let Some(project) = self.project.as_mut().filter(|p| p.dir == dir && run == self.section_run) else { continue };
            match message {
                SectionMsg::Update(event) if !self.section_cancel.as_ref().is_some_and(|c| c.load(Ordering::Relaxed)) => {
                    if let sections::Event::Progress(label) = event {
                        if let Some(review) = &mut self.review { review.generating = Some(label); }
                    } else { changed |= event.apply(project); }
                }
                SectionMsg::Update(_) => (),
                SectionMsg::Done(result) => {
                    finished = true;
                    for section in &mut project.sections {
                        if matches!(section.status,SectionStatus::Generating) { section.status = SectionStatus::Pending; changed = true; }
                    }
                    if let Some(review) = &mut self.review { review.generating = None; }
                    if let Err(error) = result { self.error = Some(error); }
                }
            }
        }
        if changed && let Some(project) = &self.project {
                if let Err(e) = project.save() { self.error = Some(format!("Could not save progress: {e:#}")); }
                if let Some(review) = &mut self.review && let Err(e) = review.audio_changed(project,None) { self.error = Some(format!("{e:#}")); }
        }
        if finished {
            self.section_rx = None;
            self.section_cancel = None;
            if !self.section_queue.is_empty() {
                let id = self.section_queue.remove(0);
                self.start_sections(Some(id));
            }
        }
    }

    fn start_generate(&mut self) {
        if self.project.as_ref().is_some_and(|p| p.workflow > 0) { return self.start_sections(None); }
        if self.project.as_ref().is_some_and(|p| p.mode == EditMode::Full) && self.review.is_some() {
            return self.start_narration();
        }
        let Some(mut project) = self.project.take() else { return };
        let (cfg, local) = (self.cfg.clone(), self.local.clone());
        self.spawn("Starting", move |progress| {
            let mut run = || -> anyhow::Result<()> {
                let s = providers::build(&cfg, &local)?;
                pipeline::generate(&mut project, &*s.voice, &*s.rewriter, progress)
            };
            let result = run().map_err(|e| format!("{e:#}"));
            Msg::Generated(result.map(|_| project))
        });
    }

    /// Speak the full rewrite while the editor stays open, so it can be played as it comes in.
    fn start_narration(&mut self) {
        let Some(project) = &self.project else { return };
        let mut project = project.clone();
        let (cfg, local) = (self.cfg.clone(), self.local.clone());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let progress = |m: &str| {
                let _ = tx.send(NarrationMsg::Progress(m.to_string()));
            };
            let on_update = |u: pipeline::Update| {
                let _ = tx.send(NarrationMsg::Update(u));
            };
            let mut run = || -> anyhow::Result<()> {
                let s = providers::build(&cfg, &local)?;
                pipeline::generate_full(&mut project, &*s.voice, &*s.rewriter, &progress, &on_update)
            };
            let _ = tx.send(NarrationMsg::Done(run().map_err(|e| format!("{e:#}"))));
        });
        self.narration = Some(rx);
        self.narration_played = false;
        self.error = None;
        if let Some(review) = &mut self.review {
            review.generating = Some("Starting".to_string());
        }
    }

    fn poll_narration(&mut self) {
        let Some(rx) = &self.narration else { return };
        let (mut changed, mut spoken, mut done, mut finished) = (false, false, None, false);
        let mut progress = None;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                NarrationMsg::Progress(p) => progress = Some(p),
                NarrationMsg::Update(update) => {
                    let is_audio = matches!(update, pipeline::Update::Narration { .. });
                    if let Some(project) = &mut self.project
                        && update.apply(project)
                    {
                        changed = true;
                        spoken |= is_audio;
                    }
                }
                NarrationMsg::Done(result) => {
                    done = Some(result);
                    finished = true;
                }
            }
        }
        if let (Some(project), Some(review)) = (&mut self.project, &mut self.review) {
            if changed {
                let _ = project.save();
                let start = (!self.narration_played && spoken).then_some(0.0);
                self.narration_played |= start.is_some();
                if let Err(e) = review.audio_changed(project, start) {
                    self.error = Some(format!("{e:#}"));
                }
            }
            if let Some(p) = progress {
                review.generating = Some(p);
            }
            if let Some(result) = done {
                review.generating = None;
                if let Err(e) = result {
                    self.error = Some(e);
                }
            }
        }
        if finished {
            self.narration = None;
        }
    }

    fn start_rewrite_full(&mut self) {
        if self.project.as_ref().is_some_and(|p| p.workflow > 0) { return self.start_sections(None); }
        let Some(mut project) = self.project.take() else { return };
        let (cfg, local) = (self.cfg.clone(), self.local.clone());
        self.spawn("Starting", move |progress| {
            let mut run = || -> anyhow::Result<()> {
                let s = providers::build(&cfg, &local)?;
                pipeline::rewrite_full(&mut project, &*s.rewriter, progress)
            };
            let result = run().map_err(|e| format!("{e:#}"));
            Msg::Generated(result.map(|_| project))
        });
    }

    fn start_export(&mut self) {
        if let Some(project) = self.project.as_ref().filter(|p| p.workflow > 0).cloned() {
            if !project.exportable() { self.error = Some("Finish or retry the remaining sections before exporting Regenerated.".into()); return; }
            self.spawn("Exporting selected version", move |_| {
                Msg::Exported(crate::timeline::export(&project).map(|out| (project,out)).map_err(|e| format!("{e:#}")))
            });
            return;
        }
        let Some(mut project) = self.project.take() else { return };
        let (cfg, local) = (self.cfg.clone(), self.local.clone());
        self.spawn("Starting", move |progress| {
            let mut run = || -> anyhow::Result<PathBuf> {
                let s = providers::build(&cfg, &local)?;
                if project.mode == EditMode::Full {
                    pipeline::generate_full(&mut project, &*s.voice, &*s.rewriter, progress, &|_| {})?;
                    project.save()?;
                } else {
                    pipeline::generate(&mut project, &*s.voice, &*s.rewriter, progress)?;
                }
                progress("Rendering video");
                pipeline::render(&project)
            };
            let result = run().map_err(|e| format!("{e:#}"));
            Msg::Exported(result.map(|out| (project, out)))
        });
    }

    fn poll_worker(&mut self) {
        let Some(rx) = &self.worker else { return };
        let mut finished = None;
        while let Ok(msg) = rx.try_recv() {
            match msg {
                Msg::Progress(p) => self.progress = p,
                other => finished = Some(other),
            }
        }
        let Some(msg) = finished else { return };
        self.worker = None;
        match msg {
            Msg::Analyzed(Ok(p)) | Msg::Generated(Ok(p)) => {
                self.project = Some(p);
                self.screen = Screen::Review;
            }
            Msg::Exported(Ok((p, out))) => {
                if p.workflow == 0 || self.project.is_none() { self.project = Some(p); }
                self.screen = Screen::Done(out);
            }
            Msg::Analyzed(Err(e)) | Msg::Generated(Err(e)) | Msg::Exported(Err(e)) => {
                self.error = Some(e);
                self.screen = if self.project.is_some() { Screen::Review } else { Screen::Record };
            }
            Msg::Progress(_) => {}
        }
    }

    /// Draw the Loom-style editor. Returns false if there is nothing to show yet.
    fn review_screen(&mut self, ui: &mut egui::Ui) -> bool {
        let (Some(review), Some(project)) = (&mut self.review, &mut self.project) else { return false };
        let out = review.show(ui, project, &mut self.error);
        if out.new_recording {
            self.cancel_sections();
            self.section_rx = None;
            self.review = None;
            self.project = None;
            self.screen = Screen::Record;
        } else if out.settings {
            self.show_settings = true;
        }
        match out.cmd {
            Some(Cmd::Generate) => self.start_generate(),
            Some(Cmd::Export) => self.start_export(),
            Some(Cmd::RewriteFull) => self.start_rewrite_full(),
            Some(Cmd::Section(id)) => self.start_sections(Some(id)),
            Some(Cmd::Cancel) => self.cancel_sections(),
            None => {}
        }
        true
    }

    fn screenshot_hook(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        shot.frames += 1;
        ctx.request_repaint();
        if shot.frames == 5
            && let (Some(t), Some(review), Some(project)) = (shot.seek, &mut self.review, &self.project)
        {
            let _ = review.jump_to(ctx, project, t);
        }
        if shot.frames == 6
            && shot.play
            && let (Some(review), Some(project)) = (&mut self.review, &self.project)
            && let Err(e) = review.play_now(project)
        {
            eprintln!("playback failed: {e:#}");
        }
        if shot.frames == shot.at {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            if let Err(e) = write_ppm(&shot.path, &image) {
                eprintln!("screenshot failed: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// Load the player for the current project once; it survives regenerate/export round trips.
    fn ensure_review(&mut self, ctx: &egui::Context) {
        let Some(project) = &self.project else { return };
        if self.review.as_ref().is_some_and(|r| r.is_for(project)) {
            return;
        }
        match Review::load(project, ctx) {
            Ok(review) => self.review = Some(review),
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                self.review = None;
                self.project = None;
                self.screen = Screen::Record;
            }
        }
    }

    fn start_recording(&mut self) {
        let (Some(screen), Some(mic)) = (self.devices.screens.get(self.screen_sel), self.devices.mics.get(self.mic_sel)) else {
            self.error = Some("No screen or microphone found. Grant permissions and press Refresh.".into());
            return;
        };
        let result = new_project_dir().map_err(anyhow::Error::from).and_then(|dir| {
            let project = Project::new_workflow(&dir);
            let rec = Recorder::start(screen, mic, &project.video())?;
            Ok((project, rec))
        });
        match result {
            Ok((project, rec)) => {
                self.live = rec.live_mic_file().map(|mic| {
                    let (cfg, local) = (self.cfg.clone(), self.local.clone());
                    LiveTranscriber::start(mic, &project.dir, cfg.denoise, Tuning::default(), move || providers::transcriber(&cfg, &local))
                });
                self.project = Some(project);
                self.recorder = Some((rec, Instant::now()));
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn stop_recording(&mut self) {
        let Some((rec, _)) = self.recorder.take() else { return };
        let live = self.live.take();
        match rec.stop() {
            Ok(captured) => {
                if let Some(project) = self.project.take() {
                    self.start_analyze(project, Some(Recorded { live, captured }));
                }
            }
            Err(e) => {
                self.project = None;
                self.error = Some(format!("{e:#}"));
            }
        }
    }

    /// Collapse the window into the recording panel while recording; put it back afterwards.
    fn sync_window(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand as Cmd;
        match (self.recorder.is_some(), self.restore.is_some()) {
            (true, false) => {
                let (size, pos, monitor) = ctx.input(|i| {
                    let v = i.viewport();
                    (v.inner_rect.map(|r| r.size()), v.outer_rect.map(|r| r.min), v.monitor_size)
                });
                self.restore = Some(WindowRestore { size: size.unwrap_or(egui::vec2(1280.0, 820.0)), pos });
                ctx.send_viewport_cmd(Cmd::Decorations(false));
                ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::AlwaysOnTop));
                ctx.send_viewport_cmd(Cmd::ContentProtected(true));
                ctx.send_viewport_cmd(Cmd::InnerSize(PANEL_SIZE));
                if let Some(monitor) = monitor {
                    ctx.send_viewport_cmd(Cmd::OuterPosition(panel_position(monitor)));
                }
            }
            (false, true) => {
                let Some(restore) = self.restore.take() else { return };
                ctx.send_viewport_cmd(Cmd::ContentProtected(false));
                ctx.send_viewport_cmd(Cmd::WindowLevel(egui::WindowLevel::Normal));
                ctx.send_viewport_cmd(Cmd::Decorations(true));
                ctx.send_viewport_cmd(Cmd::InnerSize(restore.size));
                if let Some(pos) = restore.pos {
                    ctx.send_viewport_cmd(Cmd::OuterPosition(pos));
                }
            }
            _ => {}
        }
    }

    /// The small draggable panel shown instead of the app while recording.
    fn recording_panel(&mut self, ui: &mut egui::Ui) {
        let Some(elapsed) = self.recorder.as_ref().map(|(_, started)| started.elapsed().as_secs()) else { return };
        let frame = egui::Frame::new().fill(kit::INK).stroke(egui::Stroke::new(1.0, egui::Color32::from_gray(70)));
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            let rect = ui.max_rect();
            let drag = ui.interact(rect, ui.id().with("panel-drag"), egui::Sense::drag());
            if drag.drag_started_by(egui::PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }

            let button = egui::Rect::from_center_size(egui::pos2(rect.left() + 26.0, rect.center().y), egui::vec2(32.0, 32.0));
            let stop = ui.interact(button, ui.id().with("panel-stop"), egui::Sense::click()).on_hover_text("Stop recording");
            let fill = if stop.hovered() { egui::Color32::from_rgb(168, 52, 42) } else { kit::RED };
            ui.painter().circle_filled(button.center(), 16.0, fill);
            ui.painter().rect_filled(egui::Rect::from_center_size(button.center(), egui::vec2(12.0, 12.0)), 2.0, egui::Color32::WHITE);
            ui.painter().text(
                egui::pos2(button.right() + 12.0, rect.center().y),
                egui::Align2::LEFT_CENTER,
                format!("{}:{:02}", elapsed / 60, elapsed % 60),
                egui::FontId::proportional(20.0),
                egui::Color32::WHITE,
            );
            if stop.clicked() {
                self.stop_recording();
                ui.ctx().request_repaint();
            }
        });
    }

    fn import_video(&mut self) {
        let Some(path) = rfd::FileDialog::new().add_filter("video", &["mp4", "mov", "m4v"]).pick_file() else { return };
        let result = new_project_dir().map_err(anyhow::Error::from).and_then(|dir| {
            let project = Project::new_workflow(&dir);
            std::fs::copy(&path, project.video())?;
            Ok(project)
        });
        match result {
            Ok(project) => self.start_analyze(project, None),
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn open_project(&mut self) {
        let Some(dir) = rfd::FileDialog::new().set_directory(movies_dir()).pick_folder() else { return };
        match Project::load(&dir) {
            Ok(project) => {
                self.project = Some(project);
                self.screen = Screen::Review;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
    }

    fn error_banner(&mut self, ui: &mut egui::Ui) {
        let Some(message) = self.error.clone() else { return };
        let width = kit::CARD_WIDTH.min(ui.available_width() - 32.0).max(280.0);
        ui.vertical_centered(|ui| {
            egui::Frame::new().fill(egui::Color32::from_rgb(253, 232, 230)).corner_radius(18.0).inner_margin(14.0).show(ui, |ui| {
                ui.set_width(width - 28.0);
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(kit::RED, message);
                    if ui.add(kit::button("Dismiss")).clicked() {
                        self.error = None;
                    }
                });
            });
        });
        ui.add_space(12.0);
    }

    /// Everything the selected providers need is in place.
    fn setup_ready(&self) -> bool {
        match self.cfg.speech { SpeechKind::Local => self.local.check_installed().is_ok(), SpeechKind::ElevenLabs => !self.cfg.elevenlabs_api_key.trim().is_empty() }
    }

    fn settings_ui(&mut self, ui: &mut egui::Ui) {
        kit::card(ui, |ui| {
            ui.horizontal(|ui| {
                if kit::icon_button(ui, Glyph::Back, "Back").clicked() {
                    self.show_settings = false;
                }
                ui.label(egui::RichText::new("Settings").size(24.0).strong().color(kit::INK));
            });

            kit::section(ui, "VOICE AND TRANSCRIPT");
            if kit::option_card(ui, self.cfg.speech == SpeechKind::Local, "On this Mac", "Whisper + Chatterbox. Free and private.").clicked() {
                self.cfg.speech = SpeechKind::Local;
            }
            ui.add_space(8.0);
            if kit::option_card(ui, self.cfg.speech == SpeechKind::ElevenLabs, "ElevenLabs", "Cloud voice cloning. Needs an API key.").clicked() {
                self.cfg.speech = SpeechKind::ElevenLabs;
            }
            if self.cfg.speech == SpeechKind::ElevenLabs {
                ui.add_space(8.0);
                kit::field(ui, &mut self.cfg.elevenlabs_api_key, "ElevenLabs API key", true);
            } else if let Err(e) = self.local.check_installed() {
                ui.add_space(8.0);
                ui.label(egui::RichText::new(format!("{e}")).size(13.0).color(kit::RED));
            }

            kit::section(ui, "REWRITES");
            if kit::option_card(ui, self.cfg.rewriter == RewriterKind::ClaudeCli, "Claude Code login", "Uses the claude CLI you are signed into. No key.").clicked() {
                self.cfg.rewriter = RewriterKind::ClaudeCli;
            }
            ui.add_space(8.0);
            if kit::option_card(ui, self.cfg.rewriter == RewriterKind::AnthropicApi, "Anthropic API", "Pay per use. Needs an API key.").clicked() {
                self.cfg.rewriter = RewriterKind::AnthropicApi;
            }
            if self.cfg.rewriter == RewriterKind::AnthropicApi {
                ui.add_space(8.0);
                kit::field(ui, &mut self.cfg.anthropic_api_key, "Anthropic API key", true);
                ui.add_space(8.0);
                kit::field(ui, &mut self.cfg.claude_model, "Model", false);
            }

            kit::section(ui, "AUDIO");
            kit::toggle_row(ui, "Reduce background noise", "Cleans up hiss, hum and room noise.", &mut self.cfg.denoise);
            if self.cfg.denoise && crate::media::noise_model().is_none() {
                ui.add_space(6.0);
                ui.label(egui::RichText::new("Run python/setup.sh to install the stronger neural noise model. Basic noise reduction is used until then.").size(12.5).color(kit::GRAY));
            }

            ui.add_space(8.0);
            ui.label(egui::RichText::new("ELEVENLABS_API_KEY and ANTHROPIC_API_KEY environment variables also work.").size(12.5).color(kit::GRAY));
            ui.add_space(14.0);
            if kit::primary_button(ui, "Save", kit::CORAL, kit::CORAL_HOVER, true).clicked() {
                match self.cfg.save() {
                    Ok(()) => self.show_settings = false,
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
            }
        });
    }

    fn record_ui(&mut self, ui: &mut egui::Ui) {
        kit::card(ui, |ui| {
            ui.horizontal(|ui| {
                kit::logo(ui);
                ui.add_space(6.0);
                match kit::segmented(ui, &[("Record", true), ("Import", false), ("Open", false)]) {
                    Some(1) => self.import_video(),
                    Some(2) => self.open_project(),
                    _ => {}
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if kit::icon_button(ui, Glyph::Gear, "Settings").clicked() {
                        self.show_settings = true;
                    }
                });
            });
            ui.add_space(18.0);

            let screens: Vec<String> = self.devices.screens.iter().map(|d| d.name.clone()).collect();
            let mics: Vec<String> = self.devices.mics.iter().map(|d| d.name.clone()).collect();

            let screen_label = match screens.get(self.screen_sel) {
                Some(_) if screens.len() == 1 => "Full screen".to_string(),
                Some(name) => format!("Full screen - {name}"),
                None => "No screen found".to_string(),
            };
            if kit::row(ui, Glyph::Monitor, &screen_label, Trailing::Chevron).clicked() {
                self.picker = if self.picker == Some(Picker::Screen) { None } else { Some(Picker::Screen) };
            }
            if self.picker == Some(Picker::Screen) {
                for (i, name) in screens.iter().enumerate() {
                    if kit::choice(ui, name, i == self.screen_sel).clicked() {
                        self.screen_sel = i;
                        self.picker = None;
                    }
                }
            }
            ui.add_space(10.0);

            let mic_label = mics.get(self.mic_sel).cloned().unwrap_or_else(|| "No microphone found".to_string());
            let mic_pill = if mics.is_empty() { Trailing::Pill("Off", kit::RED) } else { Trailing::Pill("On", kit::GREEN) };
            if kit::row(ui, Glyph::Mic, &mic_label, mic_pill).clicked() {
                self.picker = if self.picker == Some(Picker::Mic) { None } else { Some(Picker::Mic) };
            }
            if self.picker == Some(Picker::Mic) {
                for (i, name) in mics.iter().enumerate() {
                    if kit::choice(ui, name, i == self.mic_sel).clicked() {
                        self.mic_sel = i;
                        self.picker = None;
                    }
                }
            }
            ui.add_space(10.0);

            let ready = self.setup_ready();
            let speech = if self.cfg.speech == SpeechKind::Local { "Local voice" } else { "ElevenLabs" };
            let rewrites = if self.cfg.rewriter == RewriterKind::ClaudeCli { "Claude CLI" } else { "Claude API" };
            let pill = if ready { Trailing::Pill("Ready", kit::GREEN) } else { Trailing::Pill("Set up", kit::RED) };
            if kit::row(ui, Glyph::Voice, &format!("{speech} + {rewrites}"), pill).clicked() {
                self.show_settings = true;
            }

            ui.add_space(18.0);
            let can_record = ready && !screens.is_empty() && !mics.is_empty();
            if kit::primary_button(ui, "Start recording", kit::CORAL, kit::CORAL_HOVER, can_record).clicked() {
                self.start_recording();
            }
            ui.add_space(10.0);
            ui.vertical_centered(|ui| {
                if !ready {
                    ui.label(egui::RichText::new("Finish setting up your voice and rewrites first.").size(13.0).color(kit::GRAY));
                } else if screens.is_empty() || mics.is_empty() {
                    ui.label(egui::RichText::new("Allow screen and microphone access in System Settings, then refresh.").size(13.0).color(kit::GRAY));
                }
                if ui.add(egui::Label::new(egui::RichText::new("Refresh devices").size(13.0).color(kit::BLUE)).sense(egui::Sense::click())).clicked() {
                    self.refresh_devices();
                }
            });
        });
    }

    fn working_ui(&mut self, ui: &mut egui::Ui) {
        kit::card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(30.0);
                ui.add(egui::Spinner::new().size(44.0).color(kit::CORAL));
                ui.add_space(18.0);
                ui.label(egui::RichText::new(&self.progress).size(22.0).color(kit::INK));
                ui.add_space(6.0);
                ui.label(egui::RichText::new("This can take a minute.").size(14.0).color(kit::GRAY));
                ui.add_space(30.0);
            });
        });
    }

    fn done_ui(&mut self, ui: &mut egui::Ui, out: PathBuf) {
        kit::card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(14.0);
                let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 32.0, kit::GREEN);
                kit::draw_glyph(ui.painter(), rect.center(), Glyph::Check, egui::Color32::WHITE);
                ui.add_space(12.0);
                ui.label(egui::RichText::new("Your video is ready").size(24.0).color(kit::INK));
                ui.add_space(4.0);
                ui.label(egui::RichText::new(out.display().to_string()).size(12.5).color(kit::GRAY));
                ui.add_space(18.0);
            });
            if kit::primary_button(ui, "Reveal in Finder", kit::CORAL, kit::CORAL_HOVER, true).clicked() {
                let _ = std::process::Command::new("open").arg("-R").arg(&out).spawn();
            }
            ui.add_space(10.0);
            if kit::row(ui, Glyph::Back, "Back to editing", Trailing::None).clicked() {
                self.screen = Screen::Review;
            }
            ui.add_space(10.0);
            if kit::row(ui, Glyph::Monitor, "New recording", Trailing::None).clicked() {
                self.cancel_sections();
                self.section_rx = None;
                self.review = None;
                self.project = None;
                self.screen = Screen::Record;
            }
        });
    }
}

impl Drop for App {
    fn drop(&mut self) { if let Some(cancel) = &self.section_cancel { cancel.store(true,Ordering::Relaxed); } }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        self.poll_worker();
        self.poll_narration();
        self.poll_sections();
        if self.worker.is_some() || self.narration.is_some() || self.section_rx.is_some() || self.recorder.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        if let Some((rec, _)) = &mut self.recorder
            && rec.has_exited()
        {
            self.stop_recording();
        }

        if matches!(self.screen, Screen::Review) {
            self.ensure_review(ui.ctx());
        }
        self.screenshot_hook(ui.ctx());

        self.sync_window(ui.ctx());
        if self.recorder.is_some() {
            if self.restore.is_some() {
                crate::menubar::pin_to_screen_top(frame);
            }
            self.recording_panel(ui);
            return;
        }

        if matches!(self.screen, Screen::Review) && !self.show_settings && self.review_screen(ui) {
            return;
        }

        egui::CentralPanel::default().frame(egui::Frame::new().fill(kit::CANVAS)).show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(((ui.available_height() - 520.0) / 2.0).max(24.0));
                self.error_banner(ui);
                if self.show_settings {
                    self.settings_ui(ui);
                    return;
                }
                match &self.screen {
                    Screen::Record | Screen::Review => self.record_ui(ui),
                    Screen::Working => self.working_ui(ui),
                    Screen::Done(out) => {
                        let out = out.clone();
                        self.done_ui(ui, out);
                    }
                }
            });
        });
    }
}
