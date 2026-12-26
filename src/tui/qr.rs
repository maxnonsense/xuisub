//! QR code drawn with half blocks, two modules per character cell.

use qrcode::{Color as Module, EcLevel, QrCode};
use ratatui::{
    style::{Color, Style},
    text::{Line, Text},
};

/// Light border in modules. The standard asks for 4, but scanners cope with 2
/// and the code then fits an 80x24 terminal.
const QUIET: usize = 2;

#[derive(Debug)]
pub struct Qr {
    rows: Vec<String>,
}

impl Qr {
    /// `None` if the text is too long for a QR code.
    pub fn new(text: &str) -> Option<Self> {
        let code = QrCode::with_error_correction_level(text, EcLevel::L).ok()?;
        let width = code.width();
        let dark = |x: usize, y: usize| {
            let inside = |i: usize| i.checked_sub(QUIET).filter(|i| *i < width);
            matches!((inside(x), inside(y)), (Some(x), Some(y)) if code[(x, y)] == Module::Dark)
        };
        let size = width + 2 * QUIET;
        let rows = (0..size)
            .step_by(2)
            .map(|y| {
                (0..size)
                    .map(|x| match (dark(x, y), dark(x, y + 1)) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        (false, false) => ' ',
                    })
                    .collect()
            })
            .collect();
        Some(Self { rows })
    }

    pub fn width(&self) -> u16 {
        self.rows[0].chars().count() as u16
    }

    pub fn height(&self) -> u16 {
        self.rows.len() as u16
    }

    /// Always black on white: these palette entries don't follow the terminal theme.
    pub fn text(&self) -> Text<'_> {
        let style = Style::new().fg(Color::Indexed(16)).bg(Color::Indexed(231));
        let lines = self.rows.iter().map(|row| Line::from(row.as_str()));
        Text::from(lines.collect::<Vec<_>>()).style(style)
    }
}
