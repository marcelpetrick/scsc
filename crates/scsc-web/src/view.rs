// SPDX-License-Identifier: GPL-3.0-or-later
//! The visible part of the time axis: zoom, pan and the overview strip.

/// A span of time in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    pub from: f64,
    pub to: f64,
}

impl Window {
    /// Ten minutes: closer in there is nothing more to see.
    pub const MIN_SPAN: f64 = 600_000.0;

    /// Puts the ends in order and keeps the smallest span.
    pub fn new(from: f64, to: f64) -> Self {
        let (from, to) = if from <= to { (from, to) } else { (to, from) };
        Self {
            from,
            to: to.max(from + Self::MIN_SPAN),
        }
    }

    pub fn span(&self) -> f64 {
        self.to - self.from
    }

    pub fn contains(&self, t: f64) -> bool {
        t >= self.from && t <= self.to
    }

    /// Same span if possible, moved into the bounds.
    fn inside(from: f64, span: f64, bounds: &Self) -> Self {
        let span = span.clamp(Self::MIN_SPAN.min(bounds.span()), bounds.span());
        let from = from.clamp(bounds.from, (bounds.to - span).max(bounds.from));
        Self {
            from,
            to: from + span,
        }
    }

    /// Factors below 1 zoom in. The time at `anchor` stays where it is on the screen.
    pub fn zoom_at(&self, anchor: f64, factor: f64, bounds: &Self) -> Self {
        let span = (self.span() * factor).clamp(Self::MIN_SPAN.min(bounds.span()), bounds.span());
        let share = (anchor - self.from) / self.span();
        Self::inside(anchor - share * span, span, bounds)
    }

    pub fn pan_by(&self, ms: f64, bounds: &Self) -> Self {
        Self::inside(self.from + ms, self.span(), bounds)
    }

    pub fn clamped(&self, bounds: &Self) -> Self {
        Self::inside(self.from, self.span(), bounds)
    }

    /// After new data: who saw everything still sees everything, all others keep their part.
    pub fn follow(&self, old: &Self, new: &Self) -> Self {
        if self == old { *new } else { self.clamped(new) }
    }

    pub fn time_at(&self, x: f64, width: f64) -> f64 {
        self.from + x / width.max(1.0) * self.span()
    }

    pub fn x_of(&self, t: f64, width: f64) -> f64 {
        (t - self.from) / self.span() * width
    }
}

/// Two fingers moved from `old` to `new` (pixels): the times below them move along.
pub fn pinch(w: &Window, old: (f64, f64), new: (f64, f64), width: f64, bounds: &Window) -> Window {
    /// Fingers at the same place would mean endless zoom.
    const CLOSEST: f64 = 10.0;
    let distance = |p: (f64, f64)| (p.0 - p.1).abs().max(CLOSEST);
    let middle = |p: (f64, f64)| (p.0 + p.1) / 2.0;
    let factor = distance(old) / distance(new);
    let zoomed = w.zoom_at(w.time_at(middle(old), width), factor, bounds);
    let moved = (middle(old) - middle(new)) / width.max(1.0) * zoomed.span();
    zoomed.pan_by(moved, bounds)
}

/// What the pointer holds in the overview strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    From,
    To,
    Body,
    Outside,
}

pub fn overview_part(w: &Window, x: f64, width: f64, bounds: &Window) -> Part {
    /// To each side of an edge. Both sides together are wide enough for a finger.
    const GRIP: f64 = 12.0;
    let (from, to) = (bounds.x_of(w.from, width), bounds.x_of(w.to, width));
    let (middle, half) = ((from + to) / 2.0, (to - from) / 2.0);
    // In a narrow window the grips make room, or else it could be sized but never moved.
    let body = (half - GRIP).max(GRIP / 2.0);
    let away = (x - middle).abs();
    if away < body {
        Part::Body
    } else if away > half.max(body) + GRIP {
        Part::Outside
    } else if x < middle {
        Part::From
    } else {
        Part::To
    }
}

pub fn overview_drag(w: &Window, part: Part, dx: f64, width: f64, bounds: &Window) -> Window {
    let ms = dx / width.max(1.0) * bounds.span();
    match part {
        Part::Body | Part::Outside => w.pan_by(ms, bounds),
        Part::From => Window {
            from: (w.from + ms).min(w.to - Window::MIN_SPAN).max(bounds.from),
            to: w.to,
        },
        Part::To => Window {
            from: w.from,
            to: (w.to + ms).max(w.from + Window::MIN_SPAN).min(bounds.to),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Callers may give the ends in any order.
    #[test]
    fn a_window_puts_its_ends_in_order() {
        let day = 86_400_000.0;
        let ordered = Window {
            from: day,
            to: 3.0 * day,
        };
        assert_eq!(Window::new(day, 3.0 * day), ordered);
        assert_eq!(Window::new(3.0 * day, day), ordered);
    }
}
