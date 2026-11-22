#![no_std]
#![no_main]

use nak_sdk::{
    DISABLED_ID, Frame, Style, TextBuffer, TextSource, Tone, Ui, Variant, clicked_item, id,
    item_id, nak_main,
};

const NAME: u64 = id("name");
const MESSAGE: u64 = id("message");
const NEWSLETTER: u64 = id("newsletter");
const PUBLIC: u64 = id("public");
const SUBMIT: u64 = id("submit");
const PLAN_ID_NAME: &str = "plan";
const PLANS: [&str; 3] = ["Free", "Pro", "Team"];
const NAME_BYTES: usize = 64;
const MESSAGE_BYTES: usize = 280;
const FORM_WIDTH: u16 = 560;
const MESSAGE_HEIGHT: u16 = 96;

// @PERF The App starts all zeros and takes its first values in the first frame, because one other value puts the whole App
// and its text buffers into the .data of the .nak
#[rustfmt::skip]
struct App {
    is_initialized : bool,
    plan           : u32,
    newsletter     : bool,
    public         : bool,
    sent_count     : u32,
    sent_name      : TextBuffer<NAME_BYTES>,
    sent_plan      : u32,
    name           : TextBuffer<NAME_BYTES>,
    message        : TextBuffer<MESSAGE_BYTES>,
}

fn render(ui: &mut Ui, frame: &Frame, app: &mut App) {
    if !app.is_initialized {
        app.is_initialized = true;
        app.newsletter = true;
    }
    // Pull any user edit into app.name before checking submission at the top of render
    ui.sync_text(NAME, &mut app.name);
    apply_click(app, frame.clicked_id);
    if ui.respond(NAME).submitted || frame.clicked_id == SUBMIT {
        submit(app);
    }
    let theme = ui.theme;
    let root = Style::new().col().pad(24).gap(16).bg(theme.bg);
    ui.container(root, |ui| {
        ui.text(Style::new().font(24).text_color(theme.text), "Sign up");
        let panel = ui.style_panel().col().w(FORM_WIDTH).pad(24).gap(16);
        ui.container(panel, |ui| {
            write_fields(ui, app);
            write_choices(ui, app);
            let submit = if app.name.is_empty() {
                DISABLED_ID
            } else {
                SUBMIT
            };
            ui.button(submit, "Submit", Variant::Primary);
        });
        if app.sent_count > 0 {
            write_summary(ui, app);
        }
    });
}

fn apply_click(app: &mut App, clicked_id: u64) {
    match clicked_id {
        NEWSLETTER => app.newsletter = !app.newsletter,
        PUBLIC => app.public = !app.public,
        _ => {
            if let Some(plan) = clicked_item(clicked_id, PLAN_ID_NAME)
                && plan < PLANS.len() as u32
            {
                app.plan = plan;
            }
        }
    }
}

fn submit(app: &mut App) {
    if app.name.is_empty() {
        return;
    }
    app.sent_name.set(app.name.as_str());
    app.sent_plan = app.plan;
    app.sent_count += 1;
    app.name.clear();
    app.message.clear();
}

fn write_fields(ui: &mut Ui, app: &mut App) {
    let label = Style::new().font(16).text_color(ui.theme.text);
    ui.text(label, "Name");
    ui.text_field(NAME, &mut app.name, "Type your name and press Enter");
    ui.text(label, "Message");
    let message = ui.style_text_area(MESSAGE).h(MESSAGE_HEIGHT);
    ui.text_input(message, &mut app.message, "Anything you want to add");
    let used = app.message.len() as u32;
    ui.text(label, (used, " / ", MESSAGE_BYTES as u32, " bytes"));
}

fn write_choices(ui: &mut Ui, app: &App) {
    let label = Style::new().font(16).text_color(ui.theme.text);
    ui.text(label, "Plan");
    ui.container(ui.style_choice_group(), |ui| {
        for (index, plan) in PLANS.iter().enumerate() {
            let index = index as u32;
            ui.choice(item_id(PLAN_ID_NAME, index), *plan, index == app.plan);
        }
    });
    ui.checkbox(NEWSLETTER, "Send me the newsletter", app.newsletter);
    ui.toggle(PUBLIC, "Show my name on the public list", app.public);
}

fn write_summary(ui: &mut Ui, app: &App) {
    let rows = Style::new().col().w(FORM_WIDTH).gap(8);
    ui.container(rows, |ui| {
        ui.banner(Tone::Success, "Thanks, the form was sent.", |_| {});
        write_summary_row(ui, "Name", &app.sent_name);
        write_summary_row(ui, "Plan", PLANS[app.sent_plan as usize]);
        write_summary_row(ui, "Forms sent", app.sent_count);
    });
}

fn write_summary_row(ui: &mut Ui, label: &str, value: impl TextSource) {
    let theme = ui.theme;
    ui.container(Style::new().row().expand_w().gap(8), |ui| {
        let key_style = Style::new().w(120).font(16).text_color(theme.text_muted);
        ui.text(key_style, label);
        let value_style = Style::new()
            .wrap()
            .expand_w()
            .font(16)
            .text_color(theme.text);
        ui.text(value_style, value);
    });
}

nak_main!(
    render,
    state: App = App {
        is_initialized: false,
        plan: 0,
        newsletter: false,
        public: false,
        sent_count: 0,
        sent_name: TextBuffer::new(),
        sent_plan: 0,
        name: TextBuffer::new(),
        message: TextBuffer::new(),
    },
    title = "Form"
);
