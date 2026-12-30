//! A terminal: a program's screen, on a surface of its own that is dark in both themes, because a
//! program picks its colors once, when it starts, and nearly always for a dark one.

use std::rc::Rc;

use nsh_base::{
    Terminal, TerminalCursor, TerminalEmulator, TerminalEmulatorEvent, TerminalEmulatorFactory,
    TerminalEvent, TerminalLine, TerminalModes, TerminalPalette, TerminalSize, VtEmulator,
    terminal, theme,
};
use nsh_core::prelude::*;

/// NSH's emulator, whose answers to the program leave by a way of their own: the component would
/// hand them over as something the user typed.
struct Emulator {
    inner: VtEmulator,
    answer: Rc<dyn Fn(Vec<u8>)>,
}

impl TerminalEmulator for Emulator {
    fn feed(&mut self, bytes: &[u8]) {
        self.inner.feed(bytes);
    }
    fn resize(&mut self, size: TerminalSize) {
        self.inner.resize(size);
    }
    fn line_count(&self) -> usize {
        self.inner.line_count()
    }
    fn line(&self, index: usize) -> TerminalLine {
        self.inner.line(index)
    }
    fn screen_size(&self) -> Option<TerminalSize> {
        self.inner.screen_size()
    }
    fn cursor(&self) -> Option<TerminalCursor> {
        self.inner.cursor()
    }
    fn cursor_position(&self) -> TerminalCursor {
        self.inner.cursor_position()
    }
    fn modes(&self) -> TerminalModes {
        self.inner.modes()
    }
    fn take_events(&mut self) -> Vec<TerminalEmulatorEvent> {
        let mut events = self.inner.take_events();
        events.retain_mut(|event| match event {
            TerminalEmulatorEvent::Reply(bytes) => {
                (self.answer)(std::mem::take(bytes));
                false
            }
            _ => true,
        });
        events
    }
}

/// The colors of the text and of the surface as `#rrggbb`, for a program that asks.
pub fn terminal_colors() -> [Option<String>; 2] {
    ["terminal-foreground", "terminal"].map(|name| Some(theme().color(name)?.dark.to_hex()))
}

/// Draws what is written to `screen`. `on_size` hears the columns and rows, first once it is laid
/// out.
pub fn terminal_screen(
    screen: &ComponentRef<Terminal>,
    label: impl Fn() -> SharedString + 'static,
    on_typed: impl Fn(&str) + 'static,
    on_answer: impl Fn(Vec<u8>) + 'static,
    on_size: impl Fn(u16, u16) + 'static,
) -> impl IntoElement {
    let answer: Rc<dyn Fn(Vec<u8>)> = Rc::new(on_answer);
    provide_context(TerminalEmulatorFactory::new(move |size, scrollback| {
        Box::new(Emulator {
            inner: VtEmulator::new(size, scrollback),
            answer: answer.clone(),
        })
    }));
    view()
        .app_class("min-h-0 flex-1 overflow-hidden rounded-xl bg-terminal p-3")
        .child(
            terminal()
                .component_ref(screen)
                .test_id("terminal")
                .accessibility_label(move || Some(label()))
                .palette(move || {
                    let mut palette = TerminalPalette::default();
                    palette.foreground = theme().color("terminal-foreground").map(|c| c.dark);
                    Some(palette)
                })
                .on_data(move |typed: &SharedString| on_typed(typed))
                .on_resize(move |event: &TerminalEvent| {
                    if let TerminalEvent::Resize(cols, rows) = event {
                        let cells = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
                        on_size(cells(*cols), cells(*rows));
                    }
                })
                .flex_1(),
        )
}
