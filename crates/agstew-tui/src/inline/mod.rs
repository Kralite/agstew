//! Inline images in panes: plugin `screen.match` rules find markers in the visible text of
//! panes ([`matcher`]), and the host draws pictures in the placeholder areas ([`decoration`]).
//! The two only share [`matcher::ScreenHit`] / [`decoration::Placement`]; this module wires
//! them to the TUI (rules from the daemon, a per-pane scan cache, the frame's pane rects).

pub mod decoration;
pub mod matcher;

use crate::render::PaneHitBox;
use agstew_proto::{ScreenMatchRule, ScreenSnapshot, TaskId, TransformSpec};
use decoration::{DrawOutcome, FrameMotion, ImageDecorator, Placement};
use matcher::{CompiledRule, HitAction, ScreenHit};
use ratatui::{layout::Rect, Frame};
use ratatui_image::picker::Picker;
use std::collections::HashMap;
use std::path::PathBuf;
use std::hash::{Hash, Hasher};

#[derive(Default)]
pub struct InlineImages {
    /// `plugins_rev` of the rules held (`None`: never asked).
    pub rev: Option<u64>,
    rules: Vec<CompiledRule>,
    pub problems: Vec<String>,
    /// Per pane: (content hash, visible size) -> hits.
    scans: HashMap<TaskId, (u64, Vec<ScreenHit>)>,
    decorator: Option<ImageDecorator>,
    /// A marker is on screen but there is no picker yet: the caller makes one before the next
    /// frame (outside any synchronized update).
    pub needs_picker: bool,
    /// Kitty deletions of a decorator that was replaced.
    raw_output: String,
}

fn screen_hash(screen: &ScreenSnapshot, rows: u16, cols: u16) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (rows, cols).hash(&mut h);
    for line in screen.lines.iter().take(rows as usize) {
        for run in line {
            run.text.hash(&mut h);
        }
        0xFFu8.hash(&mut h);
    }
    h.finish()
}

impl InlineImages {
    pub fn set_rules(&mut self, rev: u64, rules: &[ScreenMatchRule], problems: Vec<String>) {
        let (compiled, errs) = matcher::compile(rules);
        self.rev = Some(rev);
        self.rules = compiled;
        self.problems = problems;
        self.problems.extend(errs);
        self.scans.clear();
    }

    /// Whether frames need the decoration pass (rules loaded, or pictures still on screen).
    pub fn active(&self) -> bool {
        !self.rules.is_empty() || self.decorator.as_ref().is_some_and(ImageDecorator::showing)
    }

    pub fn has_rules(&self) -> bool {
        !self.rules.is_empty()
    }

    /// Every `image` transform of the enabled plugins (also used by `agstew show`).
    pub fn transforms(&self) -> Vec<TransformSpec> {
        self.rules
            .iter()
            .filter(|r| r.rule.action == "image")
            .filter_map(|r| r.rule.transform.clone())
            .collect()
    }

    /// Kitty deletions to write before the next frame.
    pub fn take_raw_output(&mut self) -> String {
        let mut out = std::mem::take(&mut self.raw_output);
        out.push_str(&self.decorator.as_mut().map(ImageDecorator::take_raw_output).unwrap_or_default());
        out
    }

    /// Take the pictures the worker finished preparing: `true` when the screen must be drawn
    /// again to show them.
    pub fn poll(&mut self) -> bool {
        self.decorator.as_mut().is_some_and(ImageDecorator::poll)
    }

    /// Log lines for the TUI log (how each picture was prepared, and how long it took).
    pub fn take_logs(&mut self) -> Vec<String> {
        self.decorator.as_mut().map(ImageDecorator::take_logs).unwrap_or_default()
    }

    /// The hits of one pane (cached while its visible text is unchanged).
    fn hits(&mut self, task: &TaskId, screen: &ScreenSnapshot, rows: u16, cols: u16) -> &[ScreenHit] {
        let h = screen_hash(screen, rows, cols);
        let fresh = self.scans.get(task).is_some_and(|(old, _)| *old == h);
        if !fresh {
            let text = matcher::snapshot_rows(screen);
            let hits = matcher::scan(&self.rules, &text, rows, cols);
            self.scans.insert(task.clone(), (h, hits));
        }
        &self.scans[task].1
    }

    /// Placements for the panes drawn this frame.
    pub fn placements(&mut self, panes: &[PaneHitBox], screens: &HashMap<TaskId, ScreenSnapshot>) -> Vec<Placement> {
        let mut out = Vec::new();
        if self.rules.is_empty() {
            return out;
        }
        self.scans.retain(|t, _| panes.iter().any(|p| &p.task_id == t));
        for pane in panes {
            let Some(screen) = screens.get(&pane.task_id) else { continue };
            let inner = pane.inner_rect;
            let rows = inner.height.min(screen.lines.len() as u16);
            for hit in self.hits(&pane.task_id, screen, rows, inner.width) {
                match &hit.action {
                    HitAction::Image { path, transform, bg } => out.push(Placement::in_pane(
                        inner,
                        hit.cover,
                        hit.picture,
                        hit.plugin.clone(),
                        path.clone(),
                        transform.clone(),
                        *bg,
                    )),
                    HitAction::Notice(text) => out.push(
                        Placement::in_pane(inner, hit.cover, hit.picture, hit.plugin.clone(), PathBuf::new(), None, None)
                            .with_notice(text.clone()),
                    ),
                }
            }
        }
        out
    }

    /// Draw this frame's pictures (creating the decorator with `picker` the first time; without
    /// a picker nothing is drawn and [`Self::needs_picker`] is set when there is something to draw).
    pub fn draw(
        &mut self,
        f: &mut Frame<'_>,
        panes: &[PaneHitBox],
        screens: &HashMap<TaskId, ScreenSnapshot>,
        occluders: &[Rect],
        picker: Option<&Picker>,
        motion: &FrameMotion,
    ) -> DrawOutcome {
        if !self.active() {
            return DrawOutcome::default();
        }
        let placements = self.placements(panes, screens);
        let Some(picker) = picker else {
            self.needs_picker = !placements.is_empty();
            return DrawOutcome::default();
        };
        // A new cell size (font zoom, another screen) or protocol: prepare everything again.
        let mut replaced_showing = false;
        if self.decorator.as_ref().is_some_and(|d| !d.uses(picker)) {
            if let Some(mut old) = self.decorator.take() {
                replaced_showing = old.showing();
                old.forget_all();
                self.raw_output.push_str(&old.take_raw_output());
            }
        }
        let d = self.decorator.get_or_insert_with(|| ImageDecorator::new(picker.clone()));
        let mut out = d.draw(f, &placements, occluders, motion);
        out.needs_clear |= replaced_showing;
        out
    }
}
