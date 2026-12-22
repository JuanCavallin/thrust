//! The Codex CLI look: its TUI style guide keeps the default foreground for text, dim for
//! secondary text, bold for headers, cyan for selection and input, green for success, red for
//! failures and magenta for Codex itself; it avoids blue, yellow, black and white.

/// What a piece of text is, not what color it is.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Tone {
    #[default]
    Text,
    Dim,
    Accent,
    Brand,
    Good,
    Bad,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Style {
    pub tone: Tone,
    pub bold: bool,
}

impl Style {
    pub fn bold(mut self) -> Style {
        self.bold = true;
        self
    }

    /// The SGR parameters, empty for plain text.
    fn sgr(self) -> String {
        let color = match self.tone {
            Tone::Text => "",
            Tone::Dim => "2",
            Tone::Accent => "36",
            Tone::Brand => "35",
            Tone::Good => "32",
            Tone::Bad => "31",
        };
        match (self.bold, color) {
            (false, c) => c.to_owned(),
            (true, "") => "1".to_owned(),
            (true, c) => format!("1;{c}"),
        }
    }
}

pub(super) const TEXT: Style = Style {
    tone: Tone::Text,
    bold: false,
};
pub(super) const DIM: Style = Style {
    tone: Tone::Dim,
    bold: false,
};
pub(super) const ACCENT: Style = Style {
    tone: Tone::Accent,
    bold: false,
};
pub(super) const BRAND: Style = Style {
    tone: Tone::Brand,
    bold: false,
};
pub(super) const GOOD: Style = Style {
    tone: Tone::Good,
    bold: false,
};
pub(super) const BAD: Style = Style {
    tone: Tone::Bad,
    bold: false,
};
pub(super) const HEAD: Style = Style {
    tone: Tone::Text,
    bold: true,
};

/// Terminal cells a character takes: 0 for combining marks and joiners, 2 for wide CJK and emoji.
fn cell_width(c: char) -> usize {
    match u32::from(c) {
        0x300..=0x36f | 0x200b..=0x200f | 0xfe0f | 0x20e3 => 0,
        0x1100..=0x115f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe4f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

pub(super) fn cells(s: &str) -> usize {
    s.chars().map(cell_width).sum()
}

/// `s` cut to at most `n` cells, `…` marking a cut; never splits a wide character.
pub(super) fn fit(s: &str, n: usize) -> String {
    if cells(s) <= n {
        return s.to_owned();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        if used + cell_width(c) + 1 > n {
            break;
        }
        used += cell_width(c);
        out.push(c);
    }
    if n > 0 {
        out.push('…');
    }
    out
}

/// `s` cut to `n` cells and padded to exactly `n`.
pub(super) fn pad(s: &str, n: usize) -> String {
    let s = fit(s, n);
    let room = n.saturating_sub(cells(&s));
    s + &" ".repeat(room)
}

/// Word-wrapped rows of at most `width` cells; a longer word is broken.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(2);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        if !line.is_empty() && cells(&line) + 1 + cells(word) > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        for c in word.chars() {
            if !line.is_empty() && cells(&line) + cell_width(c) > width {
                lines.push(std::mem::take(&mut line));
            }
            line.push(c);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// One run of text; `act` makes it pressable (keyboard focus and mouse).
#[derive(Clone, Debug)]
pub(super) struct Span<A> {
    pub text: String,
    pub style: Style,
    pub act: Option<A>,
}

/// One terminal row.
#[derive(Clone, Debug)]
pub(super) struct Line<A>(pub Vec<Span<A>>);

impl<A: Clone> Line<A> {
    pub fn new() -> Line<A> {
        Line(Vec::new())
    }

    pub fn of(text: impl Into<String>, style: Style) -> Line<A> {
        Line::new().add(text, style)
    }

    pub fn add(mut self, text: impl Into<String>, style: Style) -> Line<A> {
        self.0.push(Span {
            text: text.into(),
            style,
            act: None,
        });
        self
    }

    pub fn button(mut self, text: impl Into<String>, style: Style, act: A) -> Line<A> {
        self.0.push(Span {
            text: text.into(),
            style,
            act: Some(act),
        });
        self
    }

    /// Makes every span of the row press `act`.
    pub fn press(mut self, act: &A) -> Line<A> {
        for s in &mut self.0 {
            s.act.get_or_insert_with(|| act.clone());
        }
        self
    }

    pub fn width(&self) -> usize {
        self.0.iter().map(|s| cells(&s.text)).sum()
    }

    /// Cuts the row to `width` cells, so no page can make the terminal wrap.
    pub fn cut(&mut self, width: usize) {
        let mut room = width;
        for s in &mut self.0 {
            if cells(&s.text) > room {
                s.text = fit(&s.text, room);
            }
            room -= cells(&s.text).min(room);
        }
        self.0.retain(|s| !s.text.is_empty());
    }

    /// The row cut to `width` cells, with ANSI styles when `color`.
    pub fn ansi(&self, width: usize, color: bool) -> String {
        let mut out = String::new();
        let mut room = width;
        for s in &self.0 {
            if room == 0 {
                break;
            }
            let text = fit(&s.text, room);
            room -= cells(&text).min(room);
            let sgr = if color { s.style.sgr() } else { String::new() };
            if sgr.is_empty() {
                out.push_str(&text);
            } else {
                out.push_str("\x1b[");
                out.push_str(&sgr);
                out.push('m');
                out.push_str(&text);
                out.push_str("\x1b[0m");
            }
        }
        out
    }

    /// The action under cell column `x`, else the one every word of the row shares.
    pub fn hit(&self, x: usize) -> Option<A>
    where
        A: PartialEq,
    {
        let mut at = 0;
        for s in &self.0 {
            let w = cells(&s.text);
            if x >= at && x < at + w && s.act.is_some() {
                return s.act.clone();
            }
            at += w;
        }
        let mut words = self
            .0
            .iter()
            .filter(|s| !s.text.trim().is_empty() && s.text != "› ");
        let first = words.next()?.act.as_ref()?;
        words
            .all(|s| s.act.as_ref() == Some(first))
            .then(|| first.clone())
    }
}
