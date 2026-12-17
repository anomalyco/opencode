use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::OptParentId;
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::Pal;
use rune::{El, col, el, row, spacer};

use super::super::groups::nav_key;
use super::super::view_model::{NavServer, NavSession, Row, SessionRow, Status};
use super::{App, RowLayout};

pub(super) fn view(s: &App, p: &Pal, layout: &RowLayout, height: f32, width: f32) -> El {
    let servers = [
        NavServer { key: ServerKey::new("navigation-preview-local"), name: "local".into() },
        NavServer { key: ServerKey::new("navigation-preview-remote"), name: "devbox".into() },
    ];
    let samples = [
        ("working", Status::Working, t!("navigation.status.working"), "dev", 0),
        ("approval", Status::Approval, t!("navigation.status.approval"), "sidebar-tests", 2),
        ("unread", Status::Unread, t!("navigation.status.unread"), "dev", 14),
        ("failed", Status::Failed, t!("navigation.status.failed"), "redirects", 180),
        ("pinned", Status::Idle, t!("navigation.section.pinned"), "dev", 1440),
    ];
    let now = s.now_minute_ms();
    let rows = samples.iter().enumerate().map(|(index, &(id, status, title, branch, minutes))| {
        let server = servers[usize::from(status == Status::Unread)].key.clone();
        let activity = now - minutes * 60_000;
        let session = NavSession {
            key: nav_key(&server, id).into(),
            uid: format!("layout-preview-{id}").into(),
            server,
            id: id.into(),
            parent_id: OptParentId::NONE,
            title: title.into(),
            directory: "/opencode".into(),
            project_id: None,
            project_name: "opencode".into(),
            branch: Some(branch.into()),
            detached: false,
            worktree: (status == Status::Approval).then(|| "opencode-sidebar".into()),
            running_children: if status == Status::Working { 2 } else { 0 },
            status,
            request_since: (status == Status::Approval).then_some(activity),
            run_since: (status == Status::Working).then_some(activity),
            activity,
            archived: false,
            hidden: false,
            hidden_at: None,
        };
        let sample = Row::Session(SessionRow {
            session: Rc::new(session),
            status,
            depth: 0,
            subagents: None,
            pinned: id == "pinned",
            selected: false,
            archived: false,
            surfaced: false,
            hidden_until_reply: false,
            more: Vec::new(),
        });
        super::super::row::render_row(s, p, &sample, None, index + 1, samples.len(), Some(layout), &servers, false, false, &[])
    });

    // Let the samples scroll without enabling their real session actions.
    let show_timeline = width >= 280.0 + 120.0;
    let viewport = col().min_w(0.0).h_full();
    let viewport = if show_timeline { viewport.w(280.0) } else { viewport.w_full() };
    let samples = opencode_ui::scroller::scroller("nle-preview-scroll")
        .hidden(viewport, col().w_full().px(3.0).py(16.0).inert().children(rows));
    row()
        .key("navigation-layout-preview")
        .role("group")
        .label_static(t!("navigation.layout.preview"))
        .w_full()
        .h(height)
        .clip_soft(0.0)
        .mask_fade_y(24.0 / height, 24.0 / height)
        .fill(p.bg_deep)
        .border_sides([0.0, 1.0, 0.0, 1.0], p.border_muted)
        .border_layout()
        .child(samples)
        .children(show_timeline.then(|| timeline(p)))
}

fn timeline(p: &Pal) -> El {
    let divider =
        if opencode_i18n::direction() == opencode_i18n::Direction::Rtl { [0.0, 1.0, 0.0, 0.0] } else { [0.0, 0.0, 0.0, 1.0] };
    let prompt = || row().w_full().child(spacer()).child(el().w_frac(0.4).h(28.0).radius(8.0).fill(p.layer2));
    let line = |width| el().w_frac(width).h(8.0).radius(4.0).fill(p.layer2);
    col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .clip_soft(0.0)
        .a11y_hidden()
        .fill(p.bg_base)
        .border_sides(divider, p.border_muted)
        .border_layout()
        .px(20.0)
        .py(24.0)
        .gap(12.0)
        .child(prompt())
        .child(line(0.92))
        .child(line(0.84))
        .child(line(0.60))
        .child(el().w_full().h(32.0).radius(6.0).border(1.0, p.border_muted))
        .child(line(0.88))
        .child(line(0.72))
        .child(prompt())
        .child(line(0.90))
        .child(line(0.48))
}
