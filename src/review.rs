use std::ops::Range;
use std::path::PathBuf;
use std::process::Child;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use eframe::egui::{self, Align, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};
use egui::text::{LayoutJob, TextFormat};

use crate::edl::{self, EditKind, Segments};
use crate::media::{self, read_wav, secs_to_samples, write_wav};
use crate::pipeline;
use crate::player::{self, Frame, FrameStream, PREVIEW_FPS, VideoInfo};
use crate::project::{EditMode, Item, Project, Status, SectionStatus};
use crate::speech::SpeechMap;
use crate::transcript::Tok;
use crate::voices::{Library, SavedVoice};

/// `afplay` takes a moment to start making sound; delay the video clock to match.
const AUDIO_START_LATENCY: Duration = Duration::from_millis(150);

const INK: Color32 = Color32::from_rgb(31, 33, 38);
const GRAY: Color32 = Color32::from_rgb(130, 137, 148);
const STRIKE: Color32 = Color32::from_rgb(188, 193, 201);
const BLUE: Color32 = Color32::from_rgb(70, 118, 232);
const BLUE_SOFT: Color32 = Color32::from_rgb(226, 235, 253);
const ORANGE: Color32 = Color32::from_rgb(234, 84, 48);
const AMBER: Color32 = Color32::from_rgb(235, 150, 30);
const AMBER_SOFT: Color32 = Color32::from_rgb(254, 241, 219);
const PANEL: Color32 = Color32::from_rgb(246, 247, 249);
const SELECTED: Color32 = Color32::from_rgb(255, 244, 205);

const GUTTER: f32 = 58.0;
const PARAGRAPH_GAP: f64 = 1.2;
const PARAGRAPH_CHARS: usize = 360;

pub enum Cmd {
    Generate,
    Export,
    RewriteFull,
    Section(usize),
    Cancel,
}

#[derive(Default)]
pub struct Output {
    pub cmd: Option<Cmd>,
    pub new_recording: bool,
    pub settings: bool,
}

struct Playback {
    started: Instant,
    /// Edited-timeline position at `started`.
    edit_base: f64,
    /// The cuts this playback was started with.
    segs: Segments,
    /// Which kept segment the active frame stream belongs to.
    frame_seg: usize,
    /// Original-time position of frame 0 in the active stream.
    frame_base: f64,
    frames: FrameStream,
    /// Stream for the next segment, started early so jumping a cut doesn't stall.
    next: Option<FrameStream>,
    pending: Option<Frame>,
    audio: AudioOutput,
}

enum AudioOutput { Legacy(Child), Stream(crate::streaming::Audio) }

impl Playback {
    fn edited_pos(&self) -> f64 {
        if let AudioOutput::Stream(audio) = &self.audio { return audio.position(); }
        self.edit_base + Instant::now().saturating_duration_since(self.started).as_secs_f64()
    }

    /// Where we are in the original recording.
    fn pos(&self) -> f64 {
        self.segs.to_original(self.edited_pos())
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        if let AudioOutput::Legacy(audio) = &mut self.audio {
            let _ = audio.kill();
            let _ = audio.wait();
        }
    }
}

pub struct Review {
    section_workflow: bool,
    regeneration_started: bool,
    playback_message: Option<String>,
    dir: PathBuf,
    video: PathBuf,
    info: VideoInfo,
    /// What stays after the approved cuts (everything, when playing the original).
    segments: Segments,
    size: (u32, u32),
    original: Vec<f32>,
    rate: u32,
    /// Waveform of the original recording.
    peaks: Vec<f32>,
    /// Waveform of what is heard "with fixes": re-spoken sentences spliced in.
    fixed_peaks: Vec<f32>,
    fixed_key: String,
    peak_scale: f32,
    /// Length of the extracted audio, which the waveform spans.
    audio_secs: f64,
    speech: SpeechMap,
    texture: Option<egui::TextureHandle>,
    pos: f64,
    scrubbing: bool,
    play: Option<Playback>,
    with_fixes: bool,
    last_paragraph: Option<usize>,
    selected: Option<usize>,
    show_waveform: bool,
    show_hint: bool,
    dirty: bool,
    /// What the narration being generated is up to. Playback can run meanwhile; edits that would
    /// clash with it are disabled.
    pub generating: Option<String>,
    library: Library,
    saved_voices: Vec<SavedVoice>,
    voice_name: String,
}

const PEAK_BUCKETS: usize = 4000;

/// Identifies which re-spoken audio is currently in use, so the waveform is rebuilt only when it changes.
pub fn fixed_signature(project: &Project) -> String {
    if project.workflow > 0 {
        let states: Vec<_> = project.sections.iter().map(|s| (s.id,s.revision,&s.text,match &s.status { SectionStatus::Ready { wav, .. } => Some(wav), _ => None })).collect();
        return format!("{:?}|{}|{:?}|{:?}",project.mode, project.remove_fillers,project.mutes,states);
    }
    if project.mode == EditMode::Full {
        return project.narration.as_ref().map(|n| format!("{}|{:?}", n.is_spoken(), n.status)).unwrap_or_default();
    }
    project
        .items
        .iter()
        .filter(|i| edl::edit_kind(i) == EditKind::Respeak)
        .filter_map(|i| match &i.status {
            Status::Generated { text, wav, .. } if text == i.rewrite.trim() => Some(format!("{}={}", i.sentence.id, wav.display())),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(";")
}

pub fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = Color32::WHITE;
    visuals.window_fill = Color32::WHITE;
    visuals.selection.bg_fill = BLUE;
    visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    visuals.hyperlink_color = BLUE;
    ctx.set_visuals(visuals);
    ctx.all_styles_mut(|style| {
        style.spacing.button_padding = vec2(14.0, 6.0);
        if let Some(font) = style.text_styles.get_mut(&egui::TextStyle::Button) {
            font.size = 17.0;
        }
    });
}

pub fn fmt_clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Group sentences into paragraphs: a long pause or a long run of text starts a new one.
pub fn group_paragraphs(items: &[Item]) -> Vec<Range<usize>> {
    let mut paragraphs = Vec::new();
    let mut start = 0;
    let mut chars = 0;
    for i in 0..items.len() {
        let new_paragraph = i > start
            && (items[i].sentence.start - items[i - 1].sentence.end >= PARAGRAPH_GAP || chars >= PARAGRAPH_CHARS);
        if new_paragraph {
            paragraphs.push(start..i);
            start = i;
            chars = 0;
        }
        chars += items[i].sentence.text.len();
    }
    if start < items.len() {
        paragraphs.push(start..items.len());
    }
    paragraphs
}

/// Peak amplitude per bucket, for drawing the waveform.
pub fn peaks(samples: &[f32], buckets: usize) -> Vec<f32> {
    if samples.is_empty() || buckets == 0 {
        return Vec::new();
    }
    let chunk = samples.len().div_ceil(buckets);
    samples.chunks(chunk).map(|c| c.iter().fold(0.0f32, |m, s| m.max(s.abs()))).collect()
}

/// Seconds between ruler ticks so labels stay at least ~90px apart.
pub fn tick_step(px_per_sec: f32) -> f64 {
    [1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0]
        .into_iter()
        .find(|step| *step * px_per_sec as f64 >= 90.0)
        .unwrap_or(3600.0)
}

fn upload(texture: &mut Option<egui::TextureHandle>, ctx: &egui::Context, size: (u32, u32), rgba: &[u8]) {
    let image = egui::ColorImage::from_rgba_unmultiplied([size.0 as usize, size.1 as usize], rgba);
    match texture {
        Some(t) => t.set(image, egui::TextureOptions::LINEAR),
        None => *texture = Some(ctx.load_texture("video", image, egui::TextureOptions::LINEAR)),
    }
}

fn icon_button(ui: &mut egui::Ui, diameter: f32, draw: impl FnOnce(&egui::Painter, Rect)) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(diameter, diameter), Sense::click());
    let painter = ui.painter();
    if response.hovered() {
        painter.circle_filled(rect.center(), diameter / 2.0, Color32::from_white_alpha(40));
    }
    draw(painter, rect);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn pill(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(13.0), Color32::WHITE);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(20.0, 10.0), Sense::click());
    let fill = if selected { Color32::from_white_alpha(70) } else if response.hovered() { Color32::from_white_alpha(25) } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, 12.0, fill);
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn tab(ui: &mut egui::Ui, text: &str, selected: bool) -> egui::Response {
    let color = if selected { INK } else { GRAY };
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(15.0), color);
    let (rect, response) = ui.allocate_exact_size(galley.size() + vec2(28.0, 14.0), Sense::click());
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    if selected {
        ui.painter().line_segment([pos2(rect.left() + 6.0, rect.bottom()), pos2(rect.right() - 6.0, rect.bottom())], Stroke::new(2.5, BLUE));
    } else if response.hovered() {
        ui.painter().line_segment([pos2(rect.left() + 6.0, rect.bottom()), pos2(rect.right() - 6.0, rect.bottom())], Stroke::new(2.0, STRIKE));
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl Review {
    pub fn load(project: &Project, ctx: &egui::Context) -> Result<Self> {
        let info = player::probe(&project.video())?;
        let size = info.preview_size();
        let (original, rate) = if project.workflow > 0 { (Vec::new(),media::SAMPLE_RATE) } else { read_wav(&project.original_wav())? };
        let peaks = if project.workflow > 0 { project.source_peaks.clone() } else { peaks(&original, PEAK_BUCKETS) };
        let mut sorted = peaks.clone();
        sorted.sort_by(f32::total_cmp);
        let speech = SpeechMap::new(&original, rate);
        let audio_secs = if project.workflow > 0 { project.duration } else { original.len() as f64 / rate as f64 };
        let peak_scale = sorted.get(sorted.len() * 95 / 100).copied().unwrap_or(1.0).max(0.01);
        let library = Library::default_location();
        let mut review = Self {
            saved_voices: library.list(),
            library,
            voice_name: String::new(),
            section_workflow: project.workflow > 0,
            regeneration_started: project.has_full(),
            playback_message: None,
            dir: project.dir.clone(),
            video: project.video(),
            segments: Segments::new(&[], info.duration),
            info,
            size,
            original,
            rate,
            fixed_peaks: peaks.clone(),
            fixed_key: String::new(),
            peaks,
            peak_scale,
            audio_secs,
            speech,
            texture: None,
            pos: 0.0,
            scrubbing: false,
            play: None,
            with_fixes: true,
            last_paragraph: None,
            selected: None,
            show_waveform: true,
            show_hint: true,
            dirty: false,
            generating: None,
        };
        if let Ok(rgba) = player::grab_frame(&project.video(), 0.0, size) {
            upload(&mut review.texture, ctx, size, &rgba);
        }
        Ok(review)
    }

    pub fn is_for(&self, project: &Project) -> bool {
        self.dir == project.dir
    }

    pub fn pause(&mut self) {
        if let Some(p) = self.play.take() {
            self.pos = p.pos();
        }
    }

    /// Keep the "with fixes" waveform in step with the audio that will actually play.
    fn refresh_fixed_peaks(&mut self, project: &Project) {
        let key = format!("{:?}|{}", project.mode, fixed_signature(project));
        if key == self.fixed_key {
            return;
        }
        if project.workflow > 0 {
            self.fixed_peaks = crate::timeline::waveform(project);
            self.fixed_key = key;
            return;
        }
        self.fixed_peaks = match pipeline::build_dubbed(project, &self.original, self.rate, &self.speech) {
            Ok(audio) => peaks(&audio, PEAK_BUCKETS),
            Err(_) => self.peaks.clone(),
        };
        self.fixed_key = key;
    }

    /// New narration audio has arrived. Restart playback so it is heard, or, the first time,
    /// start playing from `autoplay_from`.
    pub fn audio_changed(&mut self, project: &Project, autoplay_from: Option<f64>) -> Result<()> {
        if project.workflow > 0 {
            if let Some(Playback { audio: AudioOutput::Stream(audio), .. }) = &mut self.play && !audio.finished() {
                audio.update(&crate::timeline::Plan::new(project,!self.with_fixes))?;
            }
            return Ok(());
        }
        if let Some(p) = self.play.take() {
            self.pos = p.pos();
            drop(p);
            return self.start(project);
        }
        if let Some(from) = autoplay_from {
            self.with_fixes = true;
            self.pos = from;
            return self.start(project);
        }
        Ok(())
    }

    fn active_segments(&self, project: &Project) -> Segments {
        if project.workflow == 0 && self.with_fixes && project.mode == EditMode::Light {
            Segments::new(&edl::cuts_for(&project.items, self.info.fps, self.info.duration, project.remove_fillers, Some(&self.speech)), self.info.duration)
        } else {
            Segments::new(&[], self.info.duration)
        }
    }

    fn start(&mut self, project: &Project) -> Result<()> {
        if project.workflow > 0 {
            let pos = if self.pos >= self.info.duration-0.05 { 0.0 } else { self.pos.clamp(0.0,self.info.duration) };
            if self.with_fixes && project.mode == EditMode::Full && project.sections.is_empty() { anyhow::bail!("The regenerated script is not ready yet"); }
            let plan = crate::timeline::Plan::new(project,!self.with_fixes);
            if plan.ready_until(pos) <= pos + 0.001 { anyhow::bail!("This section is not ready yet. Choose a completed section on the waveform."); }
            let audio = crate::streaming::Audio::start(&plan,pos)?;
            let frames = player::stream_frames(&self.video,pos,self.size)?;
            self.playback_message = None;
            self.play = Some(Playback { started:Instant::now(), edit_base:pos, segs:Segments::new(&[],self.info.duration),frame_seg:0,frame_base:pos,frames,next:None,pending:None,audio:AudioOutput::Stream(audio) });
            return Ok(());
        }
        let segs = self.active_segments(project);
        let audio = if self.with_fixes {
            segs.apply_to_audio(&pipeline::build_dubbed(project, &self.original, self.rate, &self.speech)?, self.rate)
        } else {
            self.original.clone()
        };
        let pos = segs.snap_forward(self.pos);
        let edited_from = segs.to_edited(pos);
        let from = secs_to_samples(edited_from, self.rate).min(audio.len());
        std::fs::create_dir_all(project.cache_dir())?;
        let wav = project.cache_dir().join("play.wav");
        write_wav(&wav, &audio[from..], self.rate)?;
        let frames = player::stream_frames(&self.video, pos, self.size)?;
        let audio = media::play(&wav).context("start audio")?;
        self.pos = pos;
        self.play = Some(Playback {
            started: Instant::now() + AUDIO_START_LATENCY,
            edit_base: edited_from,
            frame_seg: segs.segment_at_edited(edited_from),
            frame_base: pos,
            segs,
            frames,
            next: None,
            pending: None,
            audio: AudioOutput::Legacy(audio),
        });
        Ok(())
    }

    /// Start playing from the playhead (used by the screenshot hook).
    pub fn play_now(&mut self, project: &Project) -> Result<()> {
        self.start(project)
    }

    /// Move the playhead without playing (used by the screenshot hook).
    pub fn jump_to(&mut self, ctx: &egui::Context, project: &Project, to: f64) -> Result<()> {
        self.seek(ctx, project, to, false)
    }

    fn seek(&mut self, ctx: &egui::Context, project: &Project, to: f64, resume: bool) -> Result<()> {
        self.play = None;
        self.pos = self.segments.snap_forward(to.clamp(0.0, self.info.duration));
        let rgba = player::grab_frame(&self.video, self.pos.min(self.info.duration - 0.1), self.size)?;
        upload(&mut self.texture, ctx, self.size, &rgba);
        if resume { self.start(project) } else { Ok(()) }
    }

    /// Advance the clock, hop over cuts, and show the frame that belongs to the clock.
    fn tick(&mut self, ctx: &egui::Context) {
        let (video, size) = (self.video.clone(), self.size);
        let Some(p) = self.play.as_mut() else { return };
        let edited = p.edited_pos();
        let segment = p.segs.segment_at_edited(edited);

        if segment != p.frame_seg {
            let start = p.segs.ranges()[segment].0;
            let stream = match p.next.take() {
                Some(s) if segment == p.frame_seg + 1 => Some(s),
                _ => player::stream_frames(&video, start, size).ok(),
            };
            if let Some(stream) = stream {
                p.frames = stream;
                p.pending = None;
                p.frame_base = start;
                p.frame_seg = segment;
            }
        } else if p.next.is_none() && segment + 1 < p.segs.ranges().len() && p.segs.edited_range(segment).1 - edited < 0.6 {
            p.next = player::stream_frames(&video, p.segs.ranges()[segment + 1].0, size).ok();
        }

        let pos = p.segs.to_original(edited);
        let target = ((pos - p.frame_base).max(0.0) * PREVIEW_FPS) as u64;
        let mut newest = None;
        while let Some(frame) = p.pending.take().or_else(|| p.frames.rx.try_recv().ok()) {
            if frame.idx <= target {
                newest = Some(frame);
            } else {
                p.pending = Some(frame);
                break;
            }
        }
        let finished = edited >= p.segs.edited_duration() - 0.05 || matches!(&p.audio, AudioOutput::Stream(audio) if audio.finished());
        if let AudioOutput::Stream(audio) = &p.audio {
            if let Some(error) = audio.error() { self.playback_message = Some(error); }
            else if finished && edited < self.info.duration - 0.1 { self.playback_message = Some("Playback paused at an unfinished section. Choose any ready section to continue.".into()); }
        }
        if let Some(frame) = newest {
            upload(&mut self.texture, ctx, self.size, &frame.rgba);
        }
        if !self.scrubbing {
            self.pos = pos;
        }
        if finished {
            self.play = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, project: &mut Project, error: &mut Option<String>) -> Output {
        if project.workflow > 0 { return self.show_sections(ui,project,error); }
        self.refresh_fixed_peaks(project);
        self.segments = self.active_segments(project);
        if let Some(p) = self.play.take_if(|p| p.segs != self.segments) {
            self.pos = p.pos();
            drop(p);
            if let Err(e) = self.start(project) {
                *error = Some(format!("{e:#}"));
            }
        }
        self.tick(ui.ctx());
        let mut out = Output::default();
        let mut seek: Option<f64> = None;
        let mut toggle = false;
        let mut select: Option<usize> = None;

        let white = egui::Frame::new().fill(Color32::WHITE);
        egui::Panel::top("header").frame(white.inner_margin(egui::Margin::symmetric(20, 12))).show(ui, |ui| {
            self.header_ui(ui, project, &mut out);
        });
        egui::Panel::bottom("timeline").frame(white.inner_margin(egui::Margin::symmetric(16, 8))).show(ui, |ui| {
            self.timeline_ui(ui, project, &mut seek, &mut select, &mut out);
        });
        let max_width = ui.ctx().content_rect().width() * 0.62;
        egui::Panel::left("video")
            .frame(egui::Frame::new().fill(Color32::BLACK))
            .resizable(true)
            .default_size(ui.ctx().content_rect().width() * 0.58)
            .size_range(320.0..=max_width)
            .show(ui, |ui| {
                self.video_ui(ui, &mut toggle, &mut seek);
            });
        egui::CentralPanel::default().frame(white.inner_margin(egui::Margin::symmetric(24, 0))).show(ui, |ui| {
            self.transcript_ui(ui, project, &mut seek, &mut select, error, &mut out);
        });

        if select.is_some() {
            self.selected = select;
        }
        let ctx = ui.ctx().clone();
        let result = if toggle {
            if self.play.is_some() {
                self.pause();
                Ok(())
            } else {
                self.start(project)
            }
        } else if let Some(t) = seek {
            self.seek(&ctx, project, t, self.play.is_some() || select.is_some())
        } else {
            Ok(())
        };
        if let Err(e) = result {
            *error = Some(format!("{e:#}"));
        }
        if self.dirty {
            self.dirty = false;
            let _ = project.save();
        }
        out
    }

    fn show_sections(&mut self, ui: &mut egui::Ui, project: &mut Project, error: &mut Option<String>) -> Output {
        self.refresh_fixed_peaks(project);
        self.segments = Segments::new(&[],self.info.duration);
        self.tick(ui.ctx());
        let mut out = Output::default();
        let mut seek = None;
        let mut toggle = false;
        let white = egui::Frame::new().fill(Color32::WHITE);
        egui::Panel::top("section_header").frame(white.inner_margin(12.0)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Lightdub");
                if ui.add(crate::kit::button("New Recording")).clicked() { self.pause(); out.new_recording = true; }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(crate::kit::button("Settings")).clicked() { out.settings = true; }
                });
            });
        });
        egui::Panel::bottom("section_timeline").exact_size(185.0).frame(white).show(ui, |ui| {
            egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 12, top: 12, bottom: 8 }).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(if project.mode == EditMode::Light { "Initial audio" } else { "Your regenerated voice" });
                    if project.mode == EditMode::Full {
                        let ready = project.sections.iter().filter(|s| s.ready()).count();
                        ui.colored_label(GRAY, format!("{ready} / {} sections ready · click a blue section to listen", project.sections.len()));
                    }
                    if let Some(message) = &self.playback_message { ui.colored_label(GRAY,message); }
                });
            });
            let (rect,response) = ui.allocate_exact_size(ui.available_size(),Sense::click());
            let painter = ui.painter_at(rect);
            let x = |t:f64| rect.left() + (t/self.info.duration.max(0.1)) as f32*rect.width();
            painter.rect_filled(rect,0.0,PANEL);
            if project.mode == EditMode::Full {
                for section in &project.sections {
                    let r = Rect::from_min_max(pos2(x(section.start),rect.top()),pos2(x(section.end),rect.bottom()));
                    let (fill,color,label) = match &section.status {
                        SectionStatus::Ready { .. } => (BLUE_SOFT,BLUE,"Play"),
                        SectionStatus::Generating => (PANEL,GRAY,"Generating…"),
                        SectionStatus::Failed { .. } => (Color32::from_rgb(253,232,230),ORANGE,"Failed"),
                        SectionStatus::Pending => (PANEL,GRAY,"Pending"),
                    };
                    painter.rect_filled(r.shrink(1.0),4.0,fill);
                    painter.rect_stroke(r.shrink(1.0),4.0,Stroke::new(1.0,color),egui::StrokeKind::Inside);
                    if r.width() > 45.0 { painter.text(r.left_top()+vec2(4.0,4.0),Align2::LEFT_TOP,format!("{} · {label}",section.id+1),FontId::proportional(11.0),color); }
                }
            }
            let waveform = if self.with_fixes { &self.fixed_peaks } else { &self.peaks };
            for (i,level) in waveform.iter().enumerate() {
                let px = rect.left()+i as f32/waveform.len().max(1) as f32*rect.width();
                let time = i as f64 / waveform.len().max(1) as f64 * self.info.duration;
                let disabled = self.with_fixes && project.mode == EditMode::Full
                    && !project.sections.iter().any(|s| s.ready() && time >= s.start && time < s.end);
                let half = if disabled { 2.0 } else { (level/self.peak_scale).min(1.0)*rect.height()*0.3 };
                painter.line_segment([pos2(px,rect.center().y-half),pos2(px,rect.center().y+half)],Stroke::new(1.0,if disabled { STRIKE } else { BLUE }));
            }
            if project.mode == EditMode::Light && project.remove_fillers {
                for mute in project.mutes.iter().filter(|m| !m.restored) {
                    painter.rect_filled(Rect::from_min_max(pos2(x(mute.start),rect.bottom()-7.0),pos2(x(mute.end).max(x(mute.start)+2.0),rect.bottom())),0.0,GRAY);
                }
            }
            painter.line_segment([pos2(x(self.pos),rect.top()),pos2(x(self.pos),rect.bottom())],Stroke::new(2.0,ORANGE));
            if response.clicked() && let Some(p) = response.interact_pointer_pos() {
                let time = ((p.x-rect.left())/rect.width()) as f64*self.info.duration;
                if !self.with_fixes || project.mode == EditMode::Light
                    || project.sections.iter().any(|s| s.ready() && time >= s.start && time < s.end) {
                    seek = Some(time);
                }
            }
        });
        egui::Panel::left("section_video").frame(egui::Frame::new().fill(Color32::BLACK)).resizable(true)
            .default_size(ui.ctx().content_rect().width()*0.55).show(ui,|ui| self.video_ui(ui,&mut toggle,&mut seek));
        egui::CentralPanel::default().frame(white.inner_margin(16.0)).show(ui,|ui| {
            ui.spacing_mut().item_spacing = vec2(10.0, 10.0);
            self.regeneration_started |= project.has_full() || self.generating.is_some();
            ui.horizontal_wrapped(|ui| {
                for (mode, label) in [(EditMode::Light, "Initial Transcript"), (EditMode::Full, "Regenerated Transcript")] {
                    if ui.add_enabled(mode == EditMode::Light || self.regeneration_started,
                        egui::Button::new(label).min_size(vec2(0.0, 36.0)).selected(project.mode == mode)).clicked() {
                        self.pause(); project.mode = mode; self.with_fixes = true; self.dirty = true;
                    }
                }
            });
            ui.separator();
            egui::ScrollArea::vertical().show(ui,|ui| {
                if let Some(message) = error.clone() {
                    ui.colored_label(ORANGE,message);
                    if ui.add(crate::kit::button("Dismiss")).clicked() { *error = None; }
                }
                if project.mode == EditMode::Light {
                    ui.label(egui::RichText::new("STEP 1 · REVIEW").small().color(GRAY));
                    ui.heading("Your transcript");
                    ui.label("Filler sounds are silenced. Other wording and pauses are unchanged. Click a muted word to restore it.");
                    if ui.checkbox(&mut project.remove_fillers,"Mute fillers").changed() { self.pause(); self.dirty = true; }
                    for item in &project.items {
                        ui.horizontal_wrapped(|ui| {
                            if ui.small_button(fmt_clock(item.sentence.start)).clicked() { seek = Some(item.sentence.start); }
                            for (i,word) in item.sentence.display_words().iter().enumerate() {
                                if let Some(mute) = project.mutes.iter_mut().find(|m| m.sentence == item.sentence.id && m.word == i) {
                                    let muted = !mute.restored && project.remove_fillers;
                                    let mut text = egui::RichText::new(&word.text);
                                    if muted { text = text.strikethrough().color(GRAY); }
                                    if ui.add(egui::Button::new(text).frame(false)).on_hover_text(if muted { "Restore this word" } else { "Mute this filler" }).clicked() {
                                        self.pause(); mute.restored = !mute.restored; self.dirty = true;
                                    }
                                } else { ui.label(&word.text); }
                            }
                        });
                        ui.add_space(8.0);
                    }
                    ui.add_space(20.0);
                    egui::Frame::new().fill(BLUE_SOFT).corner_radius(12.0).inner_margin(20.0).show(ui, |ui| {
                        ui.label(egui::RichText::new("Keep this transcript or generate a new one").strong().size(22.0));
                        ui.label(egui::RichText::new("Export your initial version, or improve the wording and flow before generating your voice. Your initial version is always kept.").size(16.0));
                        ui.horizontal_wrapped(|ui| {
                            if ui.add_enabled(project.exportable(), crate::kit::button("Export Initial")).clicked() { out.cmd = Some(Cmd::Export); }
                            if !self.regeneration_started && ui.add(crate::kit::accent_button("Generate Transcript")).clicked() {
                                self.regeneration_started = true;
                                self.pause(); project.mode = EditMode::Full; self.with_fixes = true;
                                out.cmd = Some(Cmd::RewriteFull);
                            }
                        });
                    });
                } else {
                    if project.sections.is_empty() && self.generating.is_some() {
                        ui.vertical_centered(|ui| {
                            ui.add_space(24.0);
                            ui.spinner();
                        });
                        return;
                    }
                    ui.label(egui::RichText::new("STEP 2 · REFINE").small().color(GRAY));
                    ui.heading("Regenerated Transcript");
                    if project.sections.is_empty() {
                        ui.add_space(24.0);
                        ui.label("Your transcript hasn't been regenerated yet.");
                        if primary_action(ui, "Retry regeneration", true).clicked() { out.cmd = Some(Cmd::RewriteFull); }
                    } else {
                        ui.label("Review or edit the wording before generating your voice.");
                    }
                    for section in &mut project.sections {
                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                ui.strong(format!("{}. {}",section.id+1,section.title));
                                ui.label(format!("{} – {}",fmt_clock(section.start),fmt_clock(section.end)));
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    if crate::kit::icon_button_enabled(ui, crate::kit::Glyph::Play, "Listen", section.ready()).clicked() { self.with_fixes = true; seek = Some(section.start); }
                                });
                            });
                            let mut text = section.text.clone();
                            if ui.add_enabled(self.generating.is_none(), egui::TextEdit::multiline(&mut text).desired_width(f32::INFINITY).desired_rows(4)).changed() {
                                self.pause();
                                section.edit(text); self.dirty = true;
                            }
                            match &section.status {
                                SectionStatus::Ready { speed, .. } => { ui.colored_label(AMBER,format!("Ready · {} words{}",section.words(),if *speed > 1.0 { format!(" · {:.2}× speed",speed) } else { String::new() })); }
                                SectionStatus::Failed { reason } => { ui.colored_label(ORANGE,reason); }
                                SectionStatus::Generating => { ui.label("Generating voice…"); }
                                SectionStatus::Pending => { ui.label("Voice not generated for this text"); }
                            }
                            if matches!(section.status, SectionStatus::Failed { .. }) && ui.add_enabled(self.generating.is_none(),crate::kit::button("Retry section"))
                                .on_hover_text("If a job is running, queues this section after it finishes.").clicked() { out.cmd = Some(Cmd::Section(section.id)); }
                            if !section.previous_text.is_empty() {
                                egui::CollapsingHeader::new("Previous wording").id_salt(section.id).show(ui,|ui| { for text in section.previous_text.iter().rev().take(3) { ui.label(text); ui.separator(); } });
                            }
                        });
                        ui.add_space(10.0);
                    }
                    if !project.sections.is_empty() {
                        ui.add_space(12.0);
                        egui::Frame::new().fill(BLUE_SOFT).corner_radius(12.0).inner_margin(20.0).show(ui, |ui| {
                            ui.label(egui::RichText::new("STEP 3 · BRING IT TO LIFE").small().color(GRAY));
                            self.voice_ui(ui, project, error);
                            if let Some(label) = &self.generating {
                                ui.horizontal(|ui| { ui.spinner(); ui.strong("Generating your voice…"); });
                                ui.label(label);
                                ui.label("Blue sections on the waveform are ready to play.");
                                if ui.add(crate::kit::button("Stop generation")).clicked() { out.cmd = Some(Cmd::Cancel); }
                            } else if project.regenerated_ready() {
                                ui.strong("Your voice is ready");
                                ui.label("Listen to the result, then export your video.");
                            } else {
                                if primary_action(ui, "Generate Voice", project.sections.iter().all(|s| !s.text.trim().is_empty())).clicked() { out.cmd = Some(Cmd::Generate); }
                            }
                            if primary_action(ui, "Export Regenerated", project.exportable()).clicked() { out.cmd = Some(Cmd::Export); }
                        });
                    }
                }
            });
        });
        // Start at a completed section even if the playhead is in an unfinished one.
        if toggle && self.play.is_none() && self.with_fixes && project.mode == EditMode::Full
            && !project.sections.iter().any(|s| s.ready() && self.pos >= s.start && self.pos < s.end)
        {
            if let Some(section) = project.sections.iter().find(|s| s.ready()) { self.pos = section.start; }
            else { toggle = false; }
        }
        if let Some(time) = seek && self.with_fixes && project.mode == EditMode::Full
            && !project.sections.iter().any(|s| s.ready() && time >= s.start && time < s.end) { seek = None; }
        let result = if toggle {
            if self.play.is_some() { self.pause(); Ok(()) } else { self.start(project) }
        } else if let Some(time) = seek { self.seek(ui.ctx(),project,time,true) } else { Ok(()) };
        if let Err(e) = result { *error = Some(format!("{e:#}")); }
        if self.dirty {
            self.dirty = false;
            if let Err(e) = project.save().and_then(|_| self.audio_changed(project,None)) { *error = Some(format!("{e:#}")); }
        }
        out
    }

    /// Pick a saved voice for this project, or save the one cloned from this recording.
    fn voice_ui(&mut self, ui: &mut egui::Ui, project: &mut Project, error: &mut Option<String>) {
        const FROM_RECORDING: &str = "From this recording";
        let idle = self.generating.is_none();
        let changeable = idle && !project.sections.iter().any(|s| s.ready());
        let current = project.saved_voice.as_ref().map(|v| v.name.clone());
        let mut chosen: Option<Option<SavedVoice>> = None;
        let mut delete = false;
        ui.horizontal_wrapped(|ui| {
            ui.label("Voice");
            ui.add_enabled_ui(changeable, |ui| {
                egui::ComboBox::from_id_salt("voice_choice")
                    .selected_text(current.clone().unwrap_or_else(|| FROM_RECORDING.to_string()))
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(current.is_none(), FROM_RECORDING).clicked() && current.is_some() {
                            chosen = Some(None);
                        }
                        for voice in &self.saved_voices {
                            let selected = current.as_deref() == Some(voice.name.as_str());
                            if ui.selectable_label(selected, &voice.name).clicked() && !selected {
                                chosen = Some(Some(voice.clone()));
                            }
                        }
                    });
                if current.is_some() && ui.add(crate::kit::button("Delete")).on_hover_text("Remove this voice from your saved voices").clicked() {
                    delete = true;
                }
            })
            .response
            .on_disabled_hover_text("The voice can only be changed before any voice is generated");
        });
        if delete && let Some(name) = &current {
            match self.library.delete(name).and_then(|_| project.choose_voice(None)) {
                Ok(()) => { self.saved_voices = self.library.list(); self.dirty = true; }
                Err(e) => *error = Some(format!("{e:#}")),
            }
        }
        if let Some(choice) = chosen {
            let result = match choice {
                Some(voice) => { let clip = self.library.reference(&voice.name); project.choose_voice(Some((voice, &clip))) }
                None => project.choose_voice(None),
            };
            match result {
                Ok(()) => self.dirty = true,
                Err(e) => *error = Some(format!("{e:#}")),
            }
        }
        if idle && project.saved_voice.is_none() && project.voice_id.is_some() && let Some(provider) = project.voice_provider.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.voice_name).hint_text("Name this voice to reuse it in other projects").desired_width(260.0));
                if ui.add_enabled(!self.voice_name.trim().is_empty(), crate::kit::button("Save voice")).clicked() {
                    match self.library.save(&self.voice_name, &project.voice_reference(), &provider, project.voice_id.as_deref()) {
                        Ok(saved) => {
                            project.saved_voice = Some(saved);
                            self.saved_voices = self.library.list();
                            self.voice_name.clear();
                            self.dirty = true;
                        }
                        Err(e) => *error = Some(format!("{e:#}")),
                    }
                }
            });
        }
    }

    fn header_ui(&mut self, ui: &mut egui::Ui, project: &mut Project, out: &mut Output) {
        let approved = if project.mode == EditMode::Full { usize::from(project.narration.is_some()) } else { project.items.iter().filter(|i| i.approved).count() };
        ui.horizontal(|ui| {
            let (rect, back) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
            let c = rect.center();
            let stroke = Stroke::new(2.0, INK);
            ui.painter().line_segment([pos2(c.x + 9.0, c.y), pos2(c.x - 9.0, c.y)], stroke);
            ui.painter().line_segment([pos2(c.x - 9.0, c.y), pos2(c.x - 1.0, c.y - 8.0)], stroke);
            ui.painter().line_segment([pos2(c.x - 9.0, c.y), pos2(c.x - 1.0, c.y + 8.0)], stroke);
            if back.on_hover_text("Back to a new recording").clicked() {
                out.new_recording = true;
            }
            let title = project.dir.file_name().map(|n| n.to_string_lossy().trim_start_matches('.').to_string()).unwrap_or_default();
            ui.label(egui::RichText::new(format!("Editing {title}")).size(24.0).strong().color(INK));

            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let export = crate::kit::accent_button("Export video");
                if ui.add_enabled(approved > 0 && self.generating.is_none(), export).on_hover_text("Speak any missing rewrites, then render final.mp4").clicked() {
                    out.cmd = Some(Cmd::Export);
                }
                if ui.add(crate::kit::button("Settings")).clicked() {
                    out.settings = true;
                }
                ui.label(egui::RichText::new("Edits are saved automatically").color(GRAY));
            });
        });
    }

    /// The two versions of the audio, above the text they describe.
    fn tabs_ui(&mut self, ui: &mut egui::Ui, project: &mut Project, out: &mut Output) {
        let sentences = project.items.len();
        let tabs = [
            (EditMode::Light, "Original + Fixes", "Your recording with fillers cut and the odd sentence replaced. Everything else stays your real voice.".to_string()),
            (
                EditMode::Full,
                "Fully Regenerated",
                if project.has_full() {
                    "Claude's rewrite of the whole transcript as one narration, spoken in your cloned voice over the video".to_string()
                } else {
                    format!("Claude rewrites the whole transcript ({sentences} sentences) as one cohesive narration, spoken in your cloned voice over the video. Costs more than light fixes.")
                },
            ),
        ];
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            for (mode, label, hover) in tabs {
                if tab(ui, label, project.mode == mode).on_hover_text(hover).clicked() && project.mode != mode && self.generating.is_none() {
                    self.pause();
                    self.selected = None;
                    if project.has_full() {
                        project.toggle_mode();
                        self.dirty = true;
                    } else {
                        out.cmd = Some(Cmd::RewriteFull);
                    }
                }
            }
        });
        ui.separator();
    }

    fn video_ui(&mut self, ui: &mut egui::Ui, toggle: &mut bool, seek: &mut Option<f64>) {
        const BAR: f32 = 64.0;
        let avail = ui.available_size();
        let room = vec2(avail.x, (avail.y - BAR).max(120.0));
        let scale = (room.x / self.size.0 as f32).min(room.y / self.size.1 as f32);
        let video = vec2(self.size.0 as f32, self.size.1 as f32) * scale;

        let top_pad = (room.y - video.y) / 2.0;
        ui.add_space(top_pad);
        ui.vertical_centered(|ui| match &self.texture {
            Some(t) => {
                ui.image((t.id(), video));
            }
            None => {
                ui.allocate_space(video);
            }
        });
        ui.add_space((room.y - video.y - top_pad).max(0.0));

        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let playing = self.play.is_some();
            if icon_button(ui, 44.0, |p, r| {
                let c = r.center();
                p.circle_stroke(c, r.width() / 2.0 - 1.0, Stroke::new(2.0, Color32::WHITE));
                if playing {
                    for dx in [-5.0, 5.0] {
                        p.rect_filled(Rect::from_center_size(pos2(c.x + dx, c.y), vec2(5.0, 18.0)), 1.0, Color32::WHITE);
                    }
                } else {
                    p.add(egui::Shape::convex_polygon(
                        vec![pos2(c.x - 6.0, c.y - 10.0), pos2(c.x - 6.0, c.y + 10.0), pos2(c.x + 10.0, c.y)],
                        Color32::WHITE,
                        Stroke::NONE,
                    ));
                }
            })
            .clicked()
            {
                *toggle = true;
            }
            for (label, delta) in [("-5", -5.0), ("+5", 5.0)] {
                let clicked = icon_button(ui, 34.0, |p, r| {
                    p.text(r.center(), egui::Align2::CENTER_CENTER, label, FontId::proportional(14.0), Color32::WHITE);
                })
                .on_hover_text(format!("{label} seconds"))
                .clicked();
                if clicked {
                    let edited = (self.segments.to_edited(self.pos) + delta).clamp(0.0, self.segments.edited_duration());
                    *seek = Some(self.segments.to_original(edited));
                }
            }
            ui.add_space(14.0);
            ui.label(
                egui::RichText::new(format!(
                    "{} / {}",
                    fmt_clock(self.segments.to_edited(self.pos)),
                    fmt_clock(self.segments.edited_duration())
                ))
                    .color(Color32::WHITE)
                    .size(15.0),
            );
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(8.0);
                let mut changed = false;
                if pill(ui, if self.section_workflow { "Selected version" } else { "With fixes" }, self.with_fixes).clicked() && !self.with_fixes {
                    self.with_fixes = true;
                    changed = true;
                }
                if pill(ui, if self.section_workflow { "Source" } else { "Original" }, !self.with_fixes).clicked() && self.with_fixes {
                    self.with_fixes = false;
                    changed = true;
                }
                ui.label(egui::RichText::new("Audio").color(Color32::from_gray(170)).size(13.0));
                if changed && self.play.is_some() {
                    *seek = Some(self.pos);
                }
            });
        });
    }

    fn timeline_ui(&mut self, ui: &mut egui::Ui, project: &mut Project, seek: &mut Option<f64>, select: &mut Option<usize>, out: &mut Output) {
        let approved = project.items.iter().filter(|i| i.approved).count();
        let flagged = project.items.iter().filter(|i| i.needs_fix).count();
        let full = project.mode == EditMode::Full;
        // In a full regeneration the narration replaces the whole recording, not just its sentences.
        let regenerated = full && project.narration.as_ref().is_some_and(|n| n.is_spoken());
        let respeak_spans: Vec<(f64, f64)> = if full {
            project.narration.iter().filter(|_| regenerated).map(|_| (0.0, f64::MAX)).collect()
        } else {
            project.items.iter().filter(|i| edl::edit_kind(i) == EditKind::Respeak).map(|i| (i.sentence.start, i.sentence.end)).collect()
        };
        let segs = self.segments.clone();
        let waveform = if self.with_fixes { self.fixed_peaks.clone() } else { self.peaks.clone() };
        let trimmed = self.info.duration - segs.edited_duration();

        ui.horizontal(|ui| {
            let label = if self.show_waveform { "Hide waveform" } else { "Show waveform" };
            if ui.add(egui::Button::new(label).frame(false)).clicked() {
                self.show_waveform = !self.show_waveform;
            }
            ui.add_space(8.0);
            if !full && ui.checkbox(&mut project.remove_fillers, "Remove fillers").on_hover_text("Cut um, uh and similar filler words from every sentence that isn't re-spoken").changed() {
                self.dirty = true;
            }
            ui.add_space(8.0);
            for (color, text) in [(BLUE, "Your voice"), (AMBER, "Re-voiced")] {
                let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                ui.painter().rect_filled(r, 3.0, color);
                ui.label(egui::RichText::new(text).color(GRAY).size(13.0));
            }
            if !self.with_fixes {
                ui.label(egui::RichText::new("Showing the original recording").color(GRAY));
            } else if trimmed > 0.05 {
                ui.label(egui::RichText::new(format!("Trimmed {trimmed:.1}s")).color(GRAY));
            }
            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                let summary = if full {
                    project.narration.as_ref().map_or(String::new(), |n| format!("{} words", n.text.split_whitespace().count()))
                } else {
                    format!("{approved} of {flagged} fixes approved")
                };
                ui.label(egui::RichText::new(summary).color(GRAY));
                if !full {
                    let gen_label = self.generating.clone().unwrap_or_else(|| "Generate voice for fixes".to_string());
                    let gen_button = crate::kit::button(gen_label);
                    let hover = "Speak rewritten sentences in your voice. Sentences that only remove words are cut from the recording and need no voice.";
                    if ui.add_enabled(!respeak_spans.is_empty() && self.generating.is_none(), gen_button).on_hover_text(hover).clicked() {
                        out.cmd = Some(Cmd::Generate);
                    }
                }
            });
        });
        ui.add_space(6.0);

        // The timeline is the edited video: only the kept parts, back to back, as blocks.
        let height = if self.show_waveform { 118.0 } else { 62.0 };
        let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
        let inner = rect.shrink2(vec2(6.0, 0.0));
        let total = segs.edited_duration().max(0.1);
        let pps = inner.width() / total as f32;
        let x_of = |edited: f64| inner.left() + edited as f32 * pps;
        let edited_of = |x: f32| (((x - inner.left()) / pps) as f64).clamp(0.0, total);
        let painter = ui.painter_at(rect);

        let ruler_h = 26.0;
        let step = tick_step(pps);
        let mut t = 0.0;
        while t <= total {
            let x = x_of(t);
            painter.line_segment([pos2(x, rect.top() + ruler_h - 8.0), pos2(x, rect.top() + ruler_h - 2.0)], Stroke::new(1.0, STRIKE));
            painter.text(pos2(x + 3.0, rect.top() + 2.0), egui::Align2::LEFT_TOP, fmt_clock(t), FontId::proportional(12.0), GRAY);
            t += step;
        }

        let lane = Rect::from_min_max(pos2(rect.left(), rect.top() + ruler_h), pos2(rect.right(), rect.bottom() - 4.0));
        let selected_span = self.selected.and_then(|i| project.items.get(i)).map(|i| (i.sentence.start, i.sentence.end));
        let blocks = segs.ranges().len();
        for (k, (a, b)) in segs.ranges().iter().copied().enumerate() {
            let (e0, e1) = segs.edited_range(k);
            let left = x_of(e0) + if k > 0 { 2.0 } else { 0.0 };
            let right = (x_of(e1) - if k + 1 < blocks { 2.0 } else { 0.0 }).max(left + 3.0);
            let block = Rect::from_min_max(pos2(left, lane.top()), pos2(right, lane.bottom()));
            let active = self.pos >= a && self.pos <= b;
            painter.rect_filled(block, 10.0, if active { BLUE_SOFT } else { Color32::from_rgb(244, 247, 254) });

            // Part of a sentence [s, e] that falls inside this block, as a rectangle.
            let span_rect = |s: f64, e: f64| -> Option<Rect> {
                let (s, e) = (s.max(a), e.min(b));
                (e > s).then(|| Rect::from_min_max(pos2(x_of(e0 + s - a), block.top()), pos2(x_of(e0 + e - a), block.bottom())))
            };
            for (s, e) in &respeak_spans {
                if let Some(r) = span_rect(*s, *e) {
                    painter.rect_filled(r, 8.0, AMBER_SOFT);
                }
            }
            if let Some((s, e)) = selected_span
                && let Some(r) = span_rect(s, e)
            {
                painter.rect_filled(r, 6.0, SELECTED);
            }

            if self.show_waveform && !waveform.is_empty() {
                let n = waveform.len();
                let (mid, max_half) = (block.center().y, block.height() / 2.0 - 8.0);
                let original_at = |x: f32| a + (edited_of(x) - e0).clamp(0.0, b - a);
                let mut x = block.left() + 5.0;
                while x < block.right() - 4.0 {
                    let (from, to) = (original_at(x), original_at(x + 3.0));
                    let (ia, ib) = ((from / self.audio_secs * n as f64) as usize, (to / self.audio_secs * n as f64) as usize + 1);
                    let level = waveform[ia.min(n - 1)..ib.max(ia + 1).min(n)].iter().fold(0.0f32, |m, v| m.max(*v));
                    let half = (level / self.peak_scale).min(1.0) * max_half + 1.5;
                    let color = if respeak_spans.iter().any(|(s, e)| from >= *s && from <= *e) { AMBER } else { BLUE };
                    painter.line_segment([pos2(x, mid - half), pos2(x, mid + half)], Stroke::new(2.0, color));
                    x += 3.0;
                }
            }
            painter.rect_stroke(block, 10.0, Stroke::new(if active { 3.0 } else { 1.8 }, if regenerated { AMBER } else { BLUE }), egui::StrokeKind::Inside);
            for (s, e) in &respeak_spans {
                if let Some(r) = span_rect(*s, *e) {
                    painter.rect_stroke(r.shrink(1.0), 8.0, Stroke::new(2.0, AMBER), egui::StrokeKind::Inside);
                }
            }
        }

        let playhead = x_of(segs.to_edited(self.pos));
        painter.line_segment([pos2(playhead, rect.top() + 6.0), pos2(playhead, rect.bottom())], Stroke::new(2.0, ORANGE));
        painter.add(egui::Shape::convex_polygon(
            vec![pos2(playhead - 6.0, rect.top() + 2.0), pos2(playhead + 6.0, rect.top() + 2.0), pos2(playhead, rect.top() + 11.0)],
            ORANGE,
            Stroke::NONE,
        ));

        if let Some(p) = response.interact_pointer_pos() {
            let original = segs.to_original(edited_of(p.x));
            if response.dragged() {
                self.pos = original;
                self.scrubbing = true;
            } else if response.clicked() {
                *seek = Some(original);
                *select = project.items.iter().position(|i| i.sentence.start <= original && original <= i.sentence.end);
            }
        }
        if response.drag_stopped() {
            self.scrubbing = false;
            *seek = Some(self.pos);
        }
    }

    fn transcript_ui(&mut self, ui: &mut egui::Ui, project: &mut Project, seek: &mut Option<f64>, select: &mut Option<usize>, error: &mut Option<String>, out: &mut Output) {
        self.tabs_ui(ui, project, out);
        let current = player::current_sentence(&project.items, self.pos);
        let current_word = current.and_then(|c| current_word(&project.items[c], self.pos).map(|w| (c, w)));
        let paragraphs = group_paragraphs(&project.items);
        let current_paragraph = current.and_then(|c| paragraphs.iter().position(|p| p.contains(&c)));
        let scroll_now = current_paragraph != self.last_paragraph;
        self.last_paragraph = current_paragraph;

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(8.0);
            if let Some(message) = error.clone() {
                egui::Frame::new().fill(Color32::from_rgb(253, 232, 230)).corner_radius(10.0).inner_margin(12.0).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.colored_label(Color32::from_rgb(180, 40, 30), message);
                        if ui.add(crate::kit::button("Dismiss")).clicked() {
                            *error = None;
                        }
                    });
                });
                ui.add_space(10.0);
            }
            if self.show_hint {
                let flagged = project.items.iter().filter(|i| i.needs_fix).count();
                let waiting = project.items.iter().filter(|i| i.needs_fix && !i.approved).count();
                egui::Frame::new().fill(BLUE_SOFT).corner_radius(10.0).inner_margin(14.0).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(egui::RichText::new("Fix mistakes without re-recording").strong().size(16.0).color(INK));
                            let full_note = "This is Claude's rewrite of the whole transcript as one narration, spoken in your cloned voice over the video instead of your recording. Edit the text, then press Generate full voice to hear it.".to_string();
                            ui.label(
                                egui::RichText::new(if project.mode == EditMode::Full { full_note } else { format!(
                                    "Claude flagged {flagged} sentence{}.{} Struck-through words (including um and uh) are cut from the video; blue words are re-spoken in your voice. Click any sentence to review it.",
                                    if flagged == 1 { "" } else { "s" },
                                    if waiting > 0 { format!(" {waiting} drop{} real words and wait{} for your OK (underlined).", if waiting == 1 { "s" } else { "" }, if waiting == 1 { "s" } else { "" }) } else { String::new() }
                                ) })
                                .color(GRAY),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(Align::TOP), |ui| {
                            if ui.add(egui::Button::new("Close").frame(false)).clicked() {
                                self.show_hint = false;
                            }
                        });
                    });
                });
                ui.add_space(14.0);
            }

            if project.mode == EditMode::Full {
                self.narration_ui(ui, project, out);
                return;
            }
            for (pi, range) in paragraphs.iter().enumerate() {
                let first = &project.items[range.start];
                let mut paragraph_rect = Rect::NOTHING;
                ui.horizontal_top(|ui| {
                    ui.allocate_ui(vec2(GUTTER, 24.0), |ui| {
                        let stamp = egui::RichText::new(fmt_clock(first.sentence.start)).color(GRAY).size(13.0);
                        if ui.add(egui::Label::new(stamp).sense(Sense::click())).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            *seek = Some(first.sentence.start);
                        }
                    });
                    let (rect, click) = self.paragraph_ui(ui, project, range.clone(), current_word);
                    paragraph_rect = rect;
                    if let Some((sentence, time)) = click {
                        *seek = Some(time);
                        *select = Some(sentence);
                    }
                });
                if scroll_now && current_paragraph == Some(pi) {
                    ui.scroll_to_rect(paragraph_rect, Some(Align::Center));
                }
                if let Some(sel) = self.selected.filter(|s| range.contains(s)) {
                    let mut close = false;
                    ui.horizontal(|ui| {
                        ui.add_space(GUTTER);
                        let remove_fillers = project.remove_fillers;
                        ui.vertical(|ui| self.card_ui(ui, &mut project.items[sel], remove_fillers, &mut close));
                    });
                    if close {
                        self.selected = None;
                    }
                }
                ui.add_space(18.0);
            }
        });
    }

    /// One paragraph of flowing transcript: unchanged words plain, removed words struck through,
    /// new words blue, and the word being spoken highlighted in orange.
    fn paragraph_ui(&self, ui: &mut egui::Ui, project: &Project, range: Range<usize>, current_word: Option<(usize, usize)>) -> (Rect, Option<(usize, f64)>) {
        let mut job = LayoutJob::default();
        job.wrap.max_width = ui.available_width() - 8.0;
        let base = TextFormat { font_id: FontId::proportional(17.0), color: INK, line_height: Some(28.0), ..Default::default() };
        let mut spans: Vec<(usize, usize, usize, f64)> = Vec::new(); // (char start, char end, sentence, time)
        let mut chars = 0usize;

        for index in range {
            let item = &project.items[index];
            let words = item.sentence.display_words();
            let selected = self.selected == Some(index);
            let suggested = item.needs_fix && !item.approved;
            let toks = edl::word_tokens(item, project.remove_fillers);
            let mut last_time = item.sentence.start;
            for tok in toks {
                let (text, time, mut format) = match &tok {
                    Tok::Keep(i) => (words[*i].text.clone(), words[*i].start, base.clone()),
                    Tok::Del(i) => {
                        let mut f = base.clone();
                        f.color = STRIKE;
                        f.strikethrough = Stroke::new(1.0, STRIKE);
                        (words[*i].text.clone(), words[*i].start, f)
                    }
                    Tok::Ins(t) => {
                        let mut f = base.clone();
                        f.color = BLUE;
                        f.background = BLUE_SOFT;
                        (t.clone(), last_time, f)
                    }
                };
                last_time = time;
                if suggested {
                    format.underline = Stroke::new(1.0, AMBER);
                }
                if selected && format.background == Color32::TRANSPARENT {
                    format.background = SELECTED;
                }
                if let (Tok::Keep(i) | Tok::Del(i), Some((cs, cw))) = (&tok, current_word)
                    && cs == index
                    && cw == *i
                {
                    format.background = ORANGE;
                    format.color = Color32::WHITE;
                    format.strikethrough = Stroke::NONE;
                }
                let piece = format!("{text} ");
                let n = piece.chars().count();
                job.append(&piece, 0.0, format);
                spans.push((chars, chars + n, index, time));
                chars += n;
            }
        }

        let galley = ui.painter().layout_job(job);
        let (rect, response) = ui.allocate_exact_size(galley.size(), Sense::click());
        ui.painter().galley(rect.min, galley.clone(), INK);
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let mut click = None;
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            let at = galley.cursor_from_pos(p - rect.min).index.0;
            click = spans.iter().find(|(a, b, ..)| at >= *a && at < *b).or(spans.last()).map(|(_, _, s, t)| (*s, *t));
        }
        (rect, click)
    }

    fn narration_ui(&mut self, ui: &mut egui::Ui, project: &mut Project, out: &mut Output) {
        let said = project.items.iter().map(|i| i.sentence.text.trim()).collect::<Vec<_>>().join(" ");
        let slot = self.info.duration;
        let Some(narration) = &mut project.narration else { return };
        let spoken = narration.is_spoken();
        let label = match &self.generating {
            Some(step) => step.clone(),
            None if spoken => "Full voice generated".to_string(),
            None => "Generate full voice".to_string(),
        };
        let button = egui::Button::new(egui::RichText::new(label).size(22.0).strong().color(Color32::WHITE))
            .fill(BLUE)
            .min_size(vec2(ui.available_width(), 60.0))
            .corner_radius(12.0);
        let hover = "Speak the whole narration in your voice, fitted to the length of the video, with the pauses shared equally between sentences.";
        if ui.add_enabled(!spoken && self.generating.is_none(), button).on_hover_text(hover).clicked() {
            out.cmd = Some(Cmd::Generate);
        }
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Regenerated narration").strong().color(BLUE));
            ui.label(egui::RichText::new(format!("{} words", narration.text.split_whitespace().count())).color(GRAY));
        });
        ui.add_space(6.0);
        let editable = self.generating.is_none();
        let edit = ui.add_enabled(
            editable,
            egui::TextEdit::multiline(&mut narration.text).desired_rows(14).desired_width(f32::INFINITY).font(FontId::proportional(17.0)),
        );
        self.dirty |= edit.changed();
        ui.add_space(6.0);
        match &narration.status {
            Status::Generated { tts_secs, speed, .. } if narration.is_spoken() => {
                let note = if *speed > 1.0 { format!(", sped up {speed:.2}x") } else { String::new() };
                ui.colored_label(Color32::from_rgb(40, 150, 80), format!("voice ready ({tts_secs:.1}s of the video's {slot:.1}s{note})"));
            }
            Status::Generated { .. } => {
                ui.colored_label(AMBER, "edited, generate voice again");
            }
            Status::KeptOriginal { reason } => {
                ui.colored_label(Color32::from_rgb(190, 50, 40), format!("keeping the original audio: {reason}. Shorten the text and generate again."));
            }
            Status::Pending => {
                ui.colored_label(AMBER, "voice not generated yet");
            }
        }
        ui.add_space(14.0);
        egui::CollapsingHeader::new("What you said").show(ui, |ui| {
            ui.label(egui::RichText::new(said).color(GRAY));
        });
    }

    fn card_ui(&mut self, ui: &mut egui::Ui, item: &mut Item, remove_fillers: bool, close: &mut bool) {
        egui::Frame::new().fill(PANEL).corner_radius(12.0).inner_margin(14.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("Claude's version").strong().color(BLUE));
                if !item.reason.is_empty() {
                    ui.label(egui::RichText::new(&item.reason).italics().color(GRAY));
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(egui::Button::new("Close").frame(false)).clicked() {
                        *close = true;
                    }
                });
            });
            if item.rewrite.is_empty() && !item.needs_fix {
                let fillers = word_tokens_removed(item, remove_fillers);
                let note = if fillers > 0 {
                    format!("Claude found nothing to fix. {fillers} filler word{} will be cut.", if fillers == 1 { "" } else { "s" })
                } else {
                    "Claude found nothing to fix here.".to_string()
                };
                ui.label(egui::RichText::new(note).color(GRAY));
                if ui.add(crate::kit::button("Write a replacement")).clicked() {
                    item.rewrite = item.sentence.text.clone();
                    item.approved = true;
                    self.dirty = true;
                }
                return;
            }
            let edit = ui.add(egui::TextEdit::multiline(&mut item.rewrite).desired_rows(2).desired_width(f32::INFINITY).font(FontId::proportional(16.0)));
            self.dirty |= edit.changed();
            let kind = edl::edit_kind(item);
            let removed = word_tokens_removed(item, remove_fillers);
            ui.horizontal(|ui| {
                self.dirty |= ui.checkbox(&mut item.approved, "Apply this fix").changed();
                match kind {
                    EditKind::Cut => {
                        let secs = edl::item_cut_secs(item, remove_fillers);
                        let text = format!("Cuts {removed} word{} ({secs:.1}s) from the video. Your own voice is kept.", if removed == 1 { "" } else { "s" });
                        ui.colored_label(Color32::from_rgb(40, 150, 80), text);
                    }
                    EditKind::Keep => {
                        let text = if removed > 0 { format!("Cuts {removed} filler word{}", if removed == 1 { "" } else { "s" }) } else { "No change".to_string() };
                        ui.label(egui::RichText::new(text).color(GRAY));
                    }
                    EditKind::Respeak => {
                        let words = item.rewrite.split_whitespace().count();
                        ui.label(egui::RichText::new(format!("Re-spoken in your voice: {words} words, {:.1}s slot", item.sentence.duration())).color(GRAY));
                        match &item.status {
                            Status::Generated { text, tts_secs, speed, .. } if text == item.rewrite.trim() => {
                                let note = if *speed > 1.0 { format!(", sped up {speed:.2}x") } else { String::new() };
                                ui.colored_label(Color32::from_rgb(40, 150, 80), format!("voice ready ({tts_secs:.1}s{note})"));
                            }
                            Status::Generated { .. } => {
                                ui.colored_label(AMBER, "edited, generate voice again");
                            }
                            Status::KeptOriginal { reason } => {
                                ui.colored_label(Color32::from_rgb(190, 50, 40), format!("keeping original: {reason}"));
                            }
                            Status::Pending => {
                                ui.colored_label(AMBER, "voice not generated yet");
                            }
                        }
                    }
                }
            });
        });
    }
}

/// How many of a sentence's words the edit removes (rewrite deletions plus filler words).
fn word_tokens_removed(item: &Item, remove_fillers: bool) -> usize {
    edl::word_tokens(item, remove_fillers).iter().filter(|t| matches!(t, Tok::Del(_))).count()
}

/// Index of the word being spoken at `pos` within the sentence, if `pos` is inside it.
fn current_word(item: &Item, pos: f64) -> Option<usize> {
    if pos < item.sentence.start - 0.05 || pos > item.sentence.end + 0.4 {
        return None;
    }
    item.sentence.display_words().iter().rposition(|w| w.start <= pos + 0.02)
}

fn primary_action(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(enabled, crate::kit::accent_button(label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Sentence;

    fn item(start: f64, end: f64, text: &str) -> Item {
        Item::new(Sentence { id: 0, text: text.into(), start, end, word_count: 1, heuristic_flags: vec![], words: vec![] })
    }

    #[test]
    fn paragraphs_break_on_long_pauses_and_long_runs() {
        let items = [item(0.0, 2.0, "a"), item(2.3, 4.0, "b"), item(6.0, 7.0, "c"), item(7.2, 8.0, "d")];
        assert_eq!(group_paragraphs(&items), vec![0..2, 2..4]);
        assert_eq!(group_paragraphs(&[]), Vec::<Range<usize>>::new());

        let long = "x".repeat(PARAGRAPH_CHARS);
        let items = [item(0.0, 1.0, &long), item(1.1, 2.0, "tail")];
        assert_eq!(group_paragraphs(&items), vec![0..1, 1..2]);
    }

    #[test]
    fn peaks_take_the_loudest_sample_per_bucket() {
        let samples = [0.1, -0.5, 0.2, 0.3, -0.05, 0.0];
        assert_eq!(peaks(&samples, 3), vec![0.5, 0.3, 0.05]);
        assert!(peaks(&[], 3).is_empty());
    }

    #[test]
    fn ruler_labels_stay_far_enough_apart() {
        assert_eq!(tick_step(200.0), 1.0);
        assert_eq!(tick_step(50.0), 2.0);
        assert_eq!(tick_step(1.0), 120.0);
        assert!(tick_step(0.001) >= 1800.0);
    }

    #[test]
    fn waveform_follows_the_re_spoken_audio_not_the_original() {
        use crate::media::write_wav;
        let dir = tempfile::tempdir().unwrap();
        let rate = 1000;
        let spoken = dir.path().join("spoken.wav");
        write_wav(&spoken, &vec![0.3f32; 1000], rate).unwrap(); // 1s of new speech

        // Silence in the original, a slot at 1.0-3.0s that gets 1s of new audio.
        let mut it = item(1.0, 3.0, "one two three four");
        it.approved = true;
        it.rewrite = "one two main three four".into(); // adds a word, so it is re-spoken
        it.status = Status::Generated { text: it.rewrite.clone(), wav: spoken, tts_secs: 1.0, speed: 1.0 };
        let mut project = Project::new(dir.path());
        project.items = vec![it];

        let original = vec![0.0f32; 4000];
        let before = peaks(&original, 4);
        let dubbed = crate::pipeline::build_dubbed(&project, &original, rate, &crate::speech::SpeechMap::new(&original, rate)).unwrap();
        let after = peaks(&dubbed, 4);
        assert_eq!(before, vec![0.0; 4]);
        assert!(after[1] > 0.29, "the second second shows the new speech: {after:?}");
        assert_eq!(after[2], 0.0, "and the rest of the slot is empty");
        assert_ne!(fixed_signature(&project), "");
        project.items[0].status = Status::Pending;
        assert_eq!(fixed_signature(&project), "", "no re-spoken audio, so the original waveform applies");
    }

    #[test]
    fn clock_has_no_tenths() {
        assert_eq!(fmt_clock(68.9), "1:08");
        assert_eq!(fmt_clock(-3.0), "0:00");
    }

    #[test]
    fn current_word_follows_the_playhead_inside_a_sentence() {
        let it = item(10.0, 14.0, "one two three four");
        assert_eq!(current_word(&it, 9.0), None);
        assert_eq!(current_word(&it, 10.1), Some(0));
        assert_eq!(current_word(&it, 12.5), Some(2));
        assert_eq!(current_word(&it, 15.0), None);
    }
}
