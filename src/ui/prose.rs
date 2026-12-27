//! What a bot writes: Markdown, set at the size messages are read at.

use std::collections::{HashMap, VecDeque};

use nsh_base::text_view::{Block, Inline, Parser, TextViewClasses};
use nsh_core::prelude::*;

use super::typography::READING;

/// Short, unformatted lines already read. Rows a virtual list recycles come back within a few
/// frames and need no second parse.
#[derive(Default)]
pub struct PlainLines {
    lines: HashMap<SharedString, SharedString>,
    order: VecDeque<SharedString>,
}

impl PlainLines {
    const KEPT: usize = 192;
    const LONGEST: usize = 2048;

    fn remember(&mut self, source: SharedString, line: SharedString) {
        if self.lines.len() >= Self::KEPT
            && let Some(old) = self.order.pop_front()
        {
            self.lines.remove(&old);
        }
        self.order.push_back(source.clone());
        self.lines.insert(source, line);
    }
}

/// `source` as headings, lists, tables and code. A plain sentence stays one text.
pub fn prose(source: SharedString, seen: Option<Stored<PlainLines>>) -> AnyElement {
    let seen = seen.filter(|_| source.len() <= PlainLines::LONGEST);
    if let Some(line) = seen.and_then(|s| s.with(|s| s.lines.get(&source).cloned())) {
        return plain(line);
    }
    let document = Parser::new().markdown(&source);
    if let [Block::Paragraph { content, .. }] = document.blocks.as_slice()
        && let [Inline::Text { text: only }] = content.as_slice()
        && document.footnotes.is_empty()
    {
        let line = SharedString::from(only.clone());
        if let Some(seen) = seen {
            seen.with(|s| s.remember(source, line.clone()));
        }
        return plain(line);
    }
    let class = |value: &str| Some(SharedString::from(value.to_owned()));
    nsh_base::text_view()
        .document(Some(document))
        .selectable(true)
        .classes(TextViewClasses {
            root: class(&format!("gap-3 text-foreground {READING}")),
            heading1: class("text-xl font-semibold"),
            heading2: class("text-lg font-semibold"),
            heading3: class("text-base font-semibold"),
            code: class("font-mono text-[13px]"),
            code_block: class("rounded-lg bg-muted"),
            code_block_code: class("font-mono text-[13px]"),
            table_cell: class("text-sm"),
            link: class("text-link"),
            ..TextViewClasses::default()
        })
        .into_element()
}

fn plain(line: SharedString) -> AnyElement {
    text(line)
        .selectable(true)
        .app_class(format!("text-foreground {READING}"))
        .into_element()
}
