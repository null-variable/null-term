//! The design of the Agent Panel: a conversation, permissions and a review. Nothing is behind it yet.

use crate::chrome::{
    Shades, badge, button, card, dot, main_button, not_ready, panel_header, preview_notice,
    right_panel, text,
};
use gpui::{
    Div, FontWeight, Hsla, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

pub const WIDTH: f32 = 460.;
const FEATURE: &str = "The Agent Panel";

pub fn agent_panel(font: &SharedString, shades: &Shades) -> impl IntoElement + use<> {
    let tools = card(shades)
        .gap(px(6.))
        .child(tool("Read", "crates/mux/src/broadcast.rs", None, shades))
        .child(tool(
            "Edit",
            "crates/mux/src/broadcast.rs",
            Some(("+24", "−6")),
            shades,
        ))
        .child(tool(
            "Write",
            "crates/mux/tests/broadcast.rs",
            Some(("+61", "")),
            shades,
        ))
        .child(tool(
            "Terminal",
            "cargo nextest run -p mux → 48 passed",
            None,
            shades,
        ));

    let permission = card(shades)
        .border_color(shades.yellow.opacity(0.45))
        .gap(px(8.))
        .child(
            row()
                .child(badge("Permission", shades.yellow))
                .child(strong("mcp · terminal.run"))
                .child(text(12., shades.muted, "Policy: Ask").ml_auto()),
        )
        .child(
            div()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .border_1()
                .border_color(shades.border)
                .bg(shades.background)
                .font_family(font.clone())
                .text_size(px(12.))
                .child("git commit -m \"mux: confirm broadcast paste\""),
        )
        .child(
            row()
                .child(not_ready(
                    main_button("agent-allow", "Allow ⏎", shades),
                    FEATURE,
                ))
                .child(not_ready(
                    button("agent-allow-session", "Allow for Session", shades),
                    FEATURE,
                ))
                .child(not_ready(
                    button("agent-deny", "Deny", shades)
                        .text_color(shades.red)
                        .border_color(shades.red.opacity(0.4)),
                    FEATURE,
                )),
        );

    let code = |line: &'static str, color: Hsla| {
        div()
            .h(px(19.5))
            .px(px(12.))
            .whitespace_nowrap()
            .text_color(color)
            .child(line)
    };
    let removed = |line| code(line, shades.red).bg(shades.red.opacity(0.12));
    let added = |line| code(line, shades.green).bg(shades.green.opacity(0.12));
    let review = card(shades)
        .p_0()
        .child(
            row()
                .px(px(12.))
                .py(px(8.))
                .border_b_1()
                .border_color(shades.border)
                .child(strong("Review"))
                .child(text(12., shades.muted, "3 files · +94 −8"))
                .child(not_ready(
                    button("agent-feedback", "1 comment → Send Feedback", shades)
                        .ml_auto()
                        .py(px(2.)),
                    FEATURE,
                )),
        )
        .child(
            text(12., shades.muted, "crates/mux/src/broadcast.rs")
                .px(px(12.))
                .py(px(6.)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .overflow_hidden()
                .font_family(font.clone())
                .text_size(px(12.))
                .child(code(
                    "41   pub fn paste(&mut self, text: &str) {",
                    shades.muted,
                ))
                .child(removed("42 -     self.send_all(text);"))
                .child(added("42 +     if self.targets.len() > 1 {"))
                .child(added("43 +         return self.confirm_paste(text);"))
                .child(added("44 +     }"))
                .child(code("45   }", shades.muted)),
        )
        .child(
            div()
                .m(px(10.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(4.))
                .bg(shades.background)
                .border_l_2()
                .border_color(shades.accent)
                .text_size(px(12.))
                .child("💬 Make the single-target confirmation a setting"),
        );

    let question = "Make broadcast paste ask for confirmation first, and add tests";
    let answer = "Added a confirmation step to the paste path that shows the target pane count. \
                  Added 3 tests.";
    let chat = div()
        .id("agent-chat")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(12.))
        .p(px(14.))
        .overflow_y_scroll()
        .child(
            div().flex().flex_none().justify_end().child(
                card(shades)
                    .max_w(px(WIDTH * 0.8))
                    .bg(shades.accent.opacity(0.12))
                    .child(question),
            ),
        )
        .child(div().flex_none().child(answer))
        .child(tools.flex_none())
        .child(permission.flex_none())
        .child(review.flex_none());

    let input = card(shades)
        .id("agent-input")
        .flex_row()
        .items_center()
        .cursor_pointer()
        .text_color(shades.muted)
        .child("Message the agent…")
        .child(text(11., shades.muted, "@file · /command · ⌘⏎ Send").ml_auto());
    right_panel(WIDTH, shades)
        .debug_selector(|| "agent-panel".into())
        .child(
            panel_header(shades)
                .child(dot(shades.blue))
                .child("Agent · Claude Code")
                .child(text(12.5, shades.muted, "(ACP)")),
        )
        .child(preview_notice(FEATURE, shades))
        .child(chat)
        .child(
            div()
                .flex_none()
                .px(px(14.))
                .py(px(12.))
                .border_t_1()
                .border_color(shades.border)
                .child(not_ready(input, FEATURE)),
        )
}

fn row() -> Div {
    div().flex().items_center().gap(px(8.))
}

fn strong(label: &'static str) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(label)
}

fn tool(
    name: &'static str,
    target: &'static str,
    changes: Option<(&'static str, &'static str)>,
    shades: &Shades,
) -> Div {
    let changes = changes.map(|(added, removed)| {
        row()
            .child(text(12., shades.green, added))
            .child(text(12., shades.red, removed))
    });
    row()
        .gap(px(6.))
        .text_size(px(12.))
        .child(text(12., shades.green, "✓"))
        .child(strong(name))
        .child(text(12., shades.muted, target).min_w_0().truncate())
        .children(changes)
}
