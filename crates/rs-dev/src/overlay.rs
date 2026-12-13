//! Hot-reload error overlay (spec §11, M4): when a stylesheet edit is
//! unparseable, the last good stylesheet keeps driving the UI and this
//! overlay explains the error on top of the scene — message, file,
//! line, column and a short source snippet — drawn with the M3 text
//! engine. It disappears on its own when the file is fixed (the app
//! clears the state on the next successful reload).
//!
//! Unknown properties are NOT errors: they come back from
//! `rs_style::parse_stylesheet` as warnings, get logged with
//! file/line, and never raise this overlay.

use rs_render::display_list::DrawCmd;
use rs_render::text::{TextAlign, TextEngine, TextStyle};
use rs_style::CssWarning;

/// Everything the overlay needs to render one error state.
#[derive(Clone, Debug)]
pub struct CssErrorInfo {
    pub message: String,
    pub file: String,
    /// 1-based line, 0 when unknown (e.g. read failure).
    pub line: u32,
    pub column: u32,
    /// The offending source line, trimmed, when available.
    pub snippet: String,
}

impl CssErrorInfo {
    /// Build from a total-parse-failure warning (the `parse failed`
    /// CssWarning) plus the offending source text.
    pub fn from_warning(warning: &CssWarning, source: &str) -> Self {
        let snippet = source
            .lines()
            .nth(warning.line.saturating_sub(1) as usize)
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        Self {
            message: warning.message.clone(),
            file: warning.filename.clone(),
            line: warning.line,
            column: warning.column,
            snippet,
        }
    }

    /// Read/IO failure (file deleted mid-save etc.).
    pub fn from_read_error(file: &str, error: &str) -> Self {
        Self {
            message: format!("could not read stylesheet: {error}"),
            file: file.to_string(),
            line: 0,
            column: 0,
            snippet: String::new(),
        }
    }

    /// The two-level error definition: an error is raised only on
    /// TOTAL parse failure (no rules recovered) or a failed read.
    /// Warnings alone (unknown properties, recovered rules) never
    /// produce an overlay.
    pub fn is_error_warning(warning: &CssWarning) -> bool {
        warning.level == rs_style::CssLevel::Error
    }
}

/// Overlay bar geometry/text constants (logical px).
const BAR_X: f32 = 12.0;
const BAR_Y: f32 = 12.0;
const BAR_PAD_X: f32 = 12.0;
const BAR_PAD_Y: f32 = 10.0;
const LINE_H: f32 = 18.0;
const FONT_SIZE: f32 = 14.0;

/// Append the overlay (dark-red bar + wrapped lines) to `scene`.
///
/// Text goes through the shared renderer's `TextEngine` (same shaping
/// cache as the app) and comes back as ordinary `DrawCmd::TextRun`s,
/// so no extra pipeline state is needed.
pub fn append_overlay(
    scene: &mut Vec<DrawCmd>,
    error: &CssErrorInfo,
    engine: &mut TextEngine,
    window_w: f32,
) {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("CSS error — {}", error.file));
    if error.line > 0 {
        lines.push(format!(
            "line {}, column {}: {}",
            error.line, error.column, error.message
        ));
    } else {
        lines.push(error.message.clone());
    }
    if !error.snippet.is_empty() {
        lines.push(error.snippet.clone());
    }
    let text = lines.join("\n");
    let style = TextStyle {
        font_size: FONT_SIZE,
        font_weight: 700,
        line_height: LINE_H,
        letter_spacing: 0.0,
    };
    let max_w = (window_w - BAR_X * 2.0 - BAR_PAD_X * 2.0).max(50.0);
    let mut shaped = engine.shape(&text, style, TextAlign::Start, max_w);
    let bar_w = (shaped.width + BAR_PAD_X * 2.0).min(window_w - BAR_X * 2.0);
    let bar_h = shaped.height + BAR_PAD_Y * 2.0;
    // Dark red bar with a lighter red border so the failure reads at
    // a glance even over a busy scene.
    scene.push(DrawCmd::RoundedRect {
        x: BAR_X,
        y: BAR_Y,
        width: bar_w,
        height: bar_h,
        style: rs_render::display_list::RoundedRect {
            radius: 8.0,
            fill: [0.45, 0.04, 0.06, 0.95],
            border_width: 1.5,
            border_color: [0.9, 0.25, 0.3, 1.0],
        },
    });
    if !shaped.glyphs.is_empty() {
        scene.push(DrawCmd::TextRun {
            x: BAR_X + BAR_PAD_X,
            y: BAR_Y + BAR_PAD_Y,
            glyphs: std::mem::take(&mut shaped.glyphs),
            color: [1.0, 1.0, 1.0, 1.0],
        });
    }
}
