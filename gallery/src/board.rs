//! Made-up bots, channels, reports and everything that waits.

use std::collections::BTreeMap;
use std::sync::Arc;

use boki_app::board::reports::Report;
use boki_app::board::{Agent, Board, ThreadInfo};
use byok_bot_collaboration::rules::{Mode, Standing};
use serde_json::{Value, from_value, json};

/// 2026-05-06 09:30 in Lisbon.
const NOW: u64 = 1_778_056_200_000;
const MINUTE: u64 = 60_000;

fn agent(id: &str, name: &str, instructions: &str, standing: Standing) -> Agent {
    Agent {
        id: format!("bot-{id}"),
        name: name.into(),
        main: id.into(),
        standing,
        mode: Mode::Auto,
        instructions: instructions.into(),
    }
}

pub fn first() -> Board {
    Board {
        agents: vec![agent("main", "Boki", "", Standing::Active)],
        thread_bots: BTreeMap::from([("main".into(), "bot-main".into())]),
        ..Board::default()
    }
}

fn about(thread: &str) -> Value {
    json!({
        "thread": thread, "turn": format!("turn-{thread}"), "root": format!("turn-{thread}"),
        "of_main": false, "authority": "owner", "owner": "owner",
    })
}

fn item(seq: u64, bot: &str, thread: &str, subject: Value) -> Value {
    json!({
        "subject": subject, "owner": "owner", "bot": bot, "thread": thread,
        "audience": {"audience": "direct_owner"}, "attention": "l2", "state": {"state": "open"},
        "created_seq": seq, "change_seq": seq, "created_at": NOW, "updated_at": NOW,
    })
}

fn topic(id: &str, title: &str, tags: &[&str], lead: &str, workers: &[(&str, &str)]) -> Value {
    json!({
        "id": id, "groupId": "desk", "title": title, "tags": tags, "pinned": id == "prices",
        "archived": id == "retro", "leadBotId": lead, "leadRevision": 1,
        "budget": (id == "prices").then_some(200_000), "budgetSpent": 72_000,
        "createdAt": NOW - 90 * MINUTE, "updatedAt": NOW - 12 * MINUTE,
        "changedSeq": 4, "viewedSeq": if id == "launch" { 1 } else { 4 }, "toMain": false,
        "workers": workers.iter().map(|(bot, status)| json!({
            "botId": bot, "calledBy": lead, "status": status, "lastAt": NOW, "threadIds": ["notes"],
        })).collect::<Vec<_>>(),
    })
}

fn post(seq: u64, topic: &str, author: &str, kind: &str, text: &str) -> Value {
    json!({
        "seq": seq, "actionId": format!("action-{seq}"), "topicId": topic, "author": author,
        "kind": kind, "text": text, "at": NOW - (10 - seq) * 6 * MINUTE, "delivered": true,
    })
}

fn report(id: &str, title: &str, date: &str, markdown: &str, data: Value) -> Value {
    json!({
        "id": id, "bot": "bot-research", "thread": "research", "origin": null, "rev": 2,
        "draft": {"title": title, "asOf": date, "markdown": markdown, "data": data},
    })
}

fn routine(id: &str, prompt: &str, lifecycle: &str, hour: i8) -> Value {
    json!({
        "id": id, "bot": "bot-main", "created_at": NOW, "lifecycle": lifecycle,
        "schedule": {"minute": 0, "hour": hour, "tz": "Europe/Lisbon"}, "prompt": prompt,
        "authority": "owner", "last": null,
        "next": (lifecycle == "active").then_some(NOW + 150 * MINUTE),
    })
}

fn read<T: serde::de::DeserializeOwned>(value: Value) -> T {
    from_value(value).expect("made-up data")
}

pub fn full() -> Board {
    let mut board = Board {
        agents: vec![
            agent("main", "Boki", "", Standing::Active),
            agent(
                "research",
                "Research",
                "Look things up, compare the options and always say where a number comes from.",
                Standing::Active,
            ),
            agent(
                "writer",
                "小文",
                "把草稿改得简短、自然。",
                Standing::Suspended,
            ),
        ],
        ..Board::default()
    };
    for (thread, bot) in [
        ("main", "bot-main"),
        ("trip", "bot-main"),
        ("invoice", "bot-main"),
        ("new", "bot-main"),
        ("research", "bot-research"),
        ("report", "bot-research"),
        ("writer", "bot-writer"),
        ("notes", "bot-writer"),
    ] {
        board.thread_bots.insert(thread.into(), bot.into());
        board.thread_info.insert(
            thread.into(),
            ThreadInfo {
                title: String::new(),
                open: true,
                model: None,
                last: None,
                review: None,
            },
        );
    }
    board.questions = read(json!([
        {
            "id": "question-1", "about": about("trip"),
            "text": "The hotel can hold a room on the river side or a quieter one at the back. Which would you like?",
            "answers": {
                "answers": "choice", "recommended": "back", "undoable": true, "default": null,
                "options": [
                    {"id": "river", "label": "River side", "consequence": null},
                    {"id": "back", "label": "Quiet room", "consequence": null},
                ],
            },
        },
        {
            "id": "question-2", "about": about("research"),
            "text": "Which year should I compare the prices with?", "answers": {"answers": "text"},
        },
    ]));
    board.inbox = read(json!([
        item(
            3,
            "bot-main",
            "trip",
            json!({"subject": "question", "question": "question-1"})
        ),
        item(
            4,
            "bot-research",
            "research",
            json!({"subject": "question", "question": "question-2"})
        ),
        item(
            1,
            "bot-research",
            "report",
            json!({"subject": "failed", "turn": "turn-report"})
        ),
        item(
            2,
            "bot-main",
            "invoice",
            json!({
                "subject": "review", "thread": "invoice", "result": "turn-invoice",
            })
        ),
    ]));
    let channel = |id: &str, name: &str, announcement: &str| {
        json!({
            "id": id, "name": name, "announcement": announcement, "archived": false,
            "createdAt": NOW, "updatedAt": NOW,
        })
    };
    board.channels = read(json!([
        channel(
            "desk",
            "Spring launch",
            "Everything for 1 June. Keep prices in euros."
        ),
        channel("home", "家里的事", ""),
    ]));
    board.topics = read(json!([
        topic(
            "prices",
            "What should the starter plan cost?",
            &["pricing"],
            "bot-research",
            &[("bot-writer", "working")]
        ),
        topic(
            "launch",
            "Launch post, first draft",
            &["writing"],
            "bot-writer",
            &[]
        ),
        topic(
            "venue",
            "Find a place for the launch evening",
            &["event", "pricing"],
            "bot-main",
            &[("bot-research", "needs_you")]
        ),
        topic(
            "retro",
            "Last year’s launch in review",
            &[],
            "bot-main",
            &[]
        ),
    ]));
    board.posts = read(json!([
        post(
            1,
            "prices",
            "owner",
            "post",
            "What should the starter plan cost? Look at the five closest products."
        ),
        post(
            2,
            "prices",
            "bot-research",
            "call",
            "@小文 please collect the public prices, I’ll check what each plan includes."
        ),
        post(
            3,
            "prices",
            "bot-writer",
            "call",
            "Four of the five start between €9 and €12 a month. The fifth has no public price."
        ),
        post(
            4,
            "prices",
            "bot-research",
            "synthesis",
            "**€10 a month** sits in the middle of the field.\n\n- Below €9 people expect limits we don’t have.\n- Above €12 we would be the most expensive.\n\nI’d start at €10 and look again after a month."
        ),
        post(
            5,
            "launch",
            "bot-writer",
            "call",
            "The first draft is ready to read."
        ),
        post(
            6,
            "venue",
            "bot-main",
            "call",
            "Two places are free on 1 June. One wants a deposit."
        ),
    ]));
    let sales = json!({
        "name": "sales.csv",
        "columns": ["Region", "April", "May", "Change"],
        "rows": [
            ["Lisbon", "1240", "1410", "14%"], ["Porto", "860", "905", "5%"],
            ["Madrid", "1520", "1490", "-2%"], ["Berlin", "990", "1180", "19%"],
            ["Paris", "1310", "1325", "1%"],
        ],
    });
    let reports: Vec<Report> = read(json!([
        report(
            "sales",
            "Sales by city",
            "2026-05-31",
            "## Where we stand\n\nMay closed **8% above April**. Berlin and Lisbon carried most of it.\n\n- Berlin grew fastest after the new partner started.\n- Madrid slipped a little; two orders moved to June.\n\nThe figures are below.",
            sales
        ),
        report(
            "prices",
            "Starter plan prices",
            "2026-05-06",
            "Four of the five closest products start between €9 and €12 a month.",
            Value::Null
        ),
    ]));
    board.reports.items = reports.into_iter().map(Arc::new).collect();
    let sheets = "https://sheets.example/mcp";
    board.reports.plugin_tools = read(json!([
        {"plugin": "Sheets", "digest": "1", "server": "sheets", "url": sheets, "tool": "prices"},
        {"plugin": "Sheets", "digest": "1", "server": "sheets", "url": sheets, "tool": "sales"},
    ]));
    // The other bots go by the model that the owner has added.
    let writer = board.agents[0].id.clone();
    let opus = "agent:claude:opus-5.6".to_owned();
    board.automation.efforts.insert(
        writer.clone(),
        boki_app::board::Effort {
            provider: opus.clone(),
            level: "high".into(),
        },
    );
    board.automation.models.insert(writer, opus);
    board.automation.tools.insert(
        "bot-research".into(),
        [("sheets".to_owned(), sheets.to_owned())].into(),
    );
    board
        .reports
        .pins
        .insert("bot-research".into(), vec!["sales".into()]);
    board.automation.routines = read(json!([
        routine(
            "routine-1",
            "Sum up my inbox and what is left from yesterday",
            "active",
            9
        ),
        routine("routine-2", "每天傍晚提醒我写日记", "paused", 18),
    ]));
    board
}
