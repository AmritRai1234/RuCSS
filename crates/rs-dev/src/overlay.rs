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

use rs_render::display_list::{Affine2, DrawCmd};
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
    // The bar never spans the window edge-to-edge: cap text width at
    // 560px so the overlay stays a corner panel on wide windows and
    // wraps instead of stretching full-width on narrow ones.
    let max_text_w = (window_w - BAR_X * 2.0 - BAR_PAD_X * 2.0).clamp(50.0, 560.0);
    let max_w = max_text_w;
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
        matrix: Affine2::IDENTITY,
        clip: None,
    });
    if !shaped.glyphs.is_empty() {
        scene.push(DrawCmd::TextRun {
            x: BAR_X + BAR_PAD_X,
            y: BAR_Y + BAR_PAD_Y,
            glyphs: std::sync::Arc::from(std::mem::take(&mut shaped.glyphs).into_boxed_slice()),
            color: [1.0, 1.0, 1.0, 1.0],
            matrix: Affine2::IDENTITY,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_render::display_list::RoundedRect;
    use rs_render::headless::{
        AdapterPreference, PROBE_CLEAR, assert_pixel_near, render_to_rgba_pref,
    };

    fn probe_error() -> CssErrorInfo {
        CssErrorInfo {
            message: "Invalid empty selector".to_string(),
            file: "hot.css".to_string(),
            line: 1,
            column: 1,
            snippet: "{{{{ not css".to_string(),
        }
    }

    /// Build the overlay scene: one known card, overlay appended on
    /// top. Returns the scene so tests can also assert structure.
    fn overlay_scene() -> Vec<DrawCmd> {
        let mut scene = vec![DrawCmd::RoundedRect {
            x: 20.0,
            y: 20.0,
            width: 160.0,
            height: 80.0,
            style: RoundedRect {
                radius: 10.0,
                fill: [0.05, 0.05, 0.15, 1.0],
                border_color: [1.0, 0.0, 0.0, 1.0],
                border_width: 4.0,
            },
            matrix: Affine2::IDENTITY,
            clip: None,
        }];
        let mut engine = TextEngine::new();
        append_overlay(&mut scene, &probe_error(), &mut engine, 200.0);
        scene
    }

    #[test]
    fn overlay_appends_bar_and_text_on_top() {
        let scene = overlay_scene();
        assert_eq!(scene.len(), 3, "card + overlay bar + overlay text");
        // Bar sits at the documented top-left position.
        match &scene[1] {
            DrawCmd::RoundedRect {
                x,
                y,
                width,
                height,
                style,
                matrix: Affine2::IDENTITY,
                clip: None,
            } => {
                assert_eq!((*x, *y), (BAR_X, BAR_Y));
                assert!(*width > 60.0 && *height > 30.0, "bar {width}x{height}");
                assert!(style.fill[0] > 0.4, "dark-red fill: {:?}", style.fill);
            }
            other => panic!("expected overlay bar, got {other:?}"),
        }
        assert!(matches!(scene[2], DrawCmd::TextRun { .. }));
    }

    /// Pixel probe: the overlay bar's dark red covers the card corner
    /// region (where the plain scene is clear background), and the
    /// white "CSS error" glyphs land inside the bar.
    ///
    /// Geometry note: at a 200px window the error text wraps inside
    /// the bar and the bar spans most of the width — (170,90) is
    /// *inside* the bar on this small surface. The "untouched card"
    /// probe therefore uses a 960px-wide window (the real overlay
    /// demo size) where the bar is a top-left corner panel.
    #[test]
    fn overlay_pixels_cover_scene_corner() {
        let mut scene = vec![DrawCmd::RoundedRect {
            x: 20.0,
            y: 20.0,
            width: 160.0,
            height: 80.0,
            style: RoundedRect {
                radius: 10.0,
                fill: [0.05, 0.05, 0.15, 1.0],
                border_color: [1.0, 0.0, 0.0, 1.0],
                border_width: 4.0,
            },
            matrix: Affine2::IDENTITY,
            clip: None,
        }];
        let mut engine = TextEngine::new();
        append_overlay(&mut scene, &probe_error(), &mut engine, 960.0);
        let clear = PROBE_CLEAR;
        let Some(img) = render_to_rgba_pref(&scene, 960, 200, 1.0, clear, AdapterPreference::Auto)
        else {
            eprintln!("SKIP: no wgpu adapter on this machine");
            return;
        };
        // (60,30) is inside the overlay bar (bar starts 12,12; the
        // unwrapped text makes it a wide top-left panel) — dark red
        // fill (linear 0.45,0.04,0.06 ≈ sRGB (178,58,70) at alpha
        // .95), red-dominant over whatever scene is beneath.
        let p = img.pixel(60, 30);
        assert!(
            p[0] > 120 && p[0] > p[2] + 40 && p[1] < 110,
            "overlay bar probe (60,30) = {p:?}, expected dark red over scene"
        );
        // Bar interior near its top-left corner is red-ish too.
        let q = img.pixel(18, 18);
        assert!(
            q[0] > 100 && q[0] > q[2],
            "overlay corner probe (18,18) = {q:?}, expected overlay on top"
        );
        // Card center (below/right of the bar) is untouched fill.
        assert_pixel_near(&img, 170, 90, [63, 63, 107, 255], 40);
        // Right of the bar (x=700) is clear background — the bar is a
        // corner panel, not a full-width banner.
        assert_pixel_near(&img, 700, 30, [39, 39, 56, 255], 32);
        // White overlay glyphs exist inside the bar region.
        let mut bright = 0u32;
        for y in 24..70 {
            for x in 24..150 {
                let g = img.pixel(x, y);
                if g[0] > 190 && g[1] > 190 && g[2] > 190 {
                    bright += 1;
                }
            }
        }
        assert!(bright > 10, "overlay glyph pixels: {bright}");
    }

    /// Without an error the scene is just the card — the overlay must
    /// not draw anything (its absence is the "disappears on fix" half
    /// of the contract, at scene level).
    #[test]
    fn no_error_no_overlay_pixels() {
        let scene = vec![DrawCmd::RoundedRect {
            x: 20.0,
            y: 20.0,
            width: 160.0,
            height: 80.0,
            style: RoundedRect {
                radius: 10.0,
                fill: [0.05, 0.05, 0.15, 1.0],
                border_color: [1.0, 0.0, 0.0, 1.0],
                border_width: 4.0,
            },
            matrix: Affine2::IDENTITY,
            clip: None,
        }];
        let clear = PROBE_CLEAR;
        let Some(img) = render_to_rgba_pref(&scene, 200, 120, 1.0, clear, AdapterPreference::Auto)
        else {
            eprintln!("SKIP: no wgpu adapter on this machine");
            return;
        };
        // Where the overlay bar would be, outside the card (x=10 is
        // left of the card's x=20 edge): clear background, no red.
        assert_pixel_near(&img, 10, 30, [39, 39, 56, 255], 32);
    }
}
