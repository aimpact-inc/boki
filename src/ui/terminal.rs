use herdr_client::Input;
use nsh_base::{Terminal, TerminalPalette, theme};
use nsh_core::prelude::*;
use nsh_herdr_terminal::Surface;

/// The colors of the text and of the surface as `#rrggbb`, for a program that asks.
pub fn terminal_colors() -> [Option<String>; 2] {
    ["terminal-foreground", "terminal"].map(|name| Some(theme().color(name)?.dark.to_hex()))
}

pub fn terminal_screen(
    surface: Surface,
    screen: &ComponentRef<Terminal>,
    label: impl Fn() -> SharedString + 'static,
    send: impl Fn(Input) + 'static,
    on_size: impl Fn(u16, u16) + 'static,
) -> impl IntoElement {
    view()
        .app_class("min-h-0 flex-1 overflow-hidden rounded-xl bg-terminal p-3")
        .child(surface.view(
            screen,
            label,
            move || {
                let mut palette = TerminalPalette::default();
                palette.foreground = theme().color("terminal-foreground").map(|c| c.dark);
                Some(palette)
            },
            send,
            on_size,
        ))
}
