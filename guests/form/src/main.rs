#![no_std]
#![no_main]

use nak_sdk::{
    DISABLED_ID, Frame, Style, TextBuffer, TextSource, Tone, Ui, Variant, id, item_id, item_index, nak_main,
};

const NAME: u64 = id("name");
const EMAIL: u64 = id("email");
const PASSWORD: u64 = id("password");
const COUNTRY: u64 = id("country");
const MESSAGE: u64 = id("message");
const TERMS: u64 = id("terms");
const NEWSLETTER: u64 = id("newsletter");
const SUBMIT: u64 = id("submit");
const SENT_NAME: u64 = id("sent_name");
const SENT_EMAIL: u64 = id("sent_email");
const PLAN_ID_NAME: &str = "plan";
const PLANS: [&str; 3] = ["Free", "Pro", "Team"];
const COUNTRIES: [&str; 6] = ["Choose a country", "Greece", "Cyprus", "Germany", "France", "Other"];
const NAME_BYTES: usize = 64;
const PASSWORD_BYTES: usize = 64;
const MESSAGE_BYTES: usize = 280;
const MIN_PASSWORD_CHARS: usize = 8;
const FORM_WIDTH: u16 = 640;
const MESSAGE_HEIGHT: u16 = 72;
const SUMMARY_KEY_WIDTH: u16 = 120;
const SEND_US: u64 = 1_200_000;
const NO_ERRORS: Errors = Errors {
    name: None,
    email: None,
    password: None,
    country: None,
    terms: None,
};

// @PERF The App starts all zeros, because one other value puts the whole App and its text buffers into the .data of the
// .nak
#[rustfmt::skip]
struct App {
    name          : TextBuffer<NAME_BYTES>,
    email         : TextBuffer<NAME_BYTES>,
    password      : TextBuffer<PASSWORD_BYTES>,
    message       : TextBuffer<MESSAGE_BYTES>,
    country       : usize,
    country_open  : bool,
    plan          : u32,
    terms         : bool,
    newsletter    : bool,
    shows_errors  : bool,
    focus_on      : u64,
    sending_until : u64,
    sent_count    : u32,
    sent_name     : TextBuffer<NAME_BYTES>,
    sent_email    : TextBuffer<NAME_BYTES>,
    sent_plan     : u32,
}

#[rustfmt::skip]
struct Errors {
    name     : Option<&'static str>,
    email    : Option<&'static str>,
    password : Option<&'static str>,
    country  : Option<&'static str>,
    terms    : Option<&'static str>,
}

impl Errors {
    fn find_first_field(&self) -> u64 {
        [
            (self.name, NAME),
            (self.email, EMAIL),
            (self.password, PASSWORD),
            (self.country, COUNTRY),
            (self.terms, TERMS),
        ]
        .into_iter()
        .find_map(|(error, id)| error.map(|_| id))
        .unwrap_or(0)
    }
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    if let Some(palette) = frame.user_palette() {
        ui.palette = palette;
    }
    // === Step 1. Read frame input and update app state ===
    let now = frame.timestamp_us();
    if app.sending_until != 0 && now >= app.sending_until {
        finish_send(app);
    }
    if app.sending_until == 0 {
        frame.update_select(COUNTRY, COUNTRIES.len(), &mut app.country, &mut app.country_open);
        apply_click(app, frame.clicked_id());
        if frame.clicked_id() == SUBMIT || frame.submitted_id() != 0 {
            submit(app, now);
        }
    }
    let is_sending = app.sending_until != 0;
    let errors = check(app);
    let shown = if app.shows_errors && !is_sending {
        &errors
    } else {
        &NO_ERRORS
    };

    // === Step 2. Emit the UI tree ===
    if app.focus_on != 0 {
        ui.request_focus(core::mem::take(&mut app.focus_on));
    }
    if is_sending {
        ui.request_redraw_at(app.sending_until);
    }
    let root = ui.style_page().pad(24).gap(16);
    ui.container(root, |ui| {
        ui.text(Style::new().font_size(24), "Sign up");
        let panel = ui.style_panel().w(FORM_WIDTH).pad(24).gap(16);
        ui.container(panel, |ui| {
            write_fields(ui, app, shown, is_sending);
            write_choices(ui, app, shown, is_sending);
            let (submit, label) = if is_sending {
                (DISABLED_ID, "Sending…")
            } else {
                (SUBMIT, "Submit")
            };
            ui.button(submit, label, Variant::Primary);
        });
        if app.sent_count > 0 {
            write_summary(ui, app);
        }
    });
}

fn apply_click(app: &mut App, clicked_id: u64) {
    match clicked_id {
        TERMS => app.terms = !app.terms,
        NEWSLETTER => app.newsletter = !app.newsletter,
        _ => {
            if let Some(plan) = item_index(clicked_id, PLAN_ID_NAME)
                && plan < PLANS.len() as u32
            {
                app.plan = plan;
            }
        }
    }
}

fn submit(app: &mut App, now: u64) {
    app.shows_errors = true;
    app.focus_on = check(app).find_first_field();
    if app.focus_on == 0 {
        app.sending_until = now + SEND_US;
    }
}

fn finish_send(app: &mut App) {
    app.sent_name.set(app.name.as_str());
    app.sent_email.set(app.email.as_str());
    app.sent_plan = app.plan;
    app.sent_count += 1;
    app.name.clear();
    app.email.clear();
    app.password.clear();
    app.message.clear();
    app.country = 0;
    app.terms = false;
    app.shows_errors = false;
    app.sending_until = 0;
}

fn check(app: &App) -> Errors {
    let name = app.name.as_str().trim();
    let password_chars = app.password.as_str().chars().count();
    Errors {
        name: name.is_empty().then_some("Enter your name"),
        email: (!is_email(app.email.as_str())).then_some("Enter an email like name@example.com"),
        password: (password_chars < MIN_PASSWORD_CHARS).then_some("At least 8 characters"),
        country: (app.country == 0).then_some("Choose your country"),
        terms: (!app.terms).then_some("Accept the terms to sign up"),
    }
}

fn is_email(text: &str) -> bool {
    let Some((user, domain)) = text.trim().split_once('@') else {
        return false;
    };
    let is_user_char = |ch: char| ch.is_ascii_alphanumeric() || "._%+-".contains(ch);
    let is_label = |label: &str| {
        !label.is_empty()
            && label.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    let top = domain.rsplit('.').next().unwrap_or("");
    !user.is_empty()
        && user.chars().all(is_user_char)
        && domain.contains('.')
        && domain.split('.').all(is_label)
        && top.len() >= 2
        && top.chars().all(|ch| ch.is_ascii_alphabetic())
}

fn write_fields(ui: &mut Ui, app: &mut App, errors: &Errors, is_sending: bool) {
    let row = Style::new().expand_w().gap(16);
    ui.row(row, |ui| {
        write_field(ui, NAME, "Name", errors.name, is_sending, |ui, id| {
            ui.text_field(id, &mut app.name, "Ada Lovelace")
                .invalid(errors.name.is_some());
        });
        write_field(ui, EMAIL, "Email", errors.email, is_sending, |ui, id| {
            ui.text_field(id, &mut app.email, "name@example.com")
                .invalid(errors.email.is_some());
        });
    });
    ui.row(row, |ui| {
        write_field(ui, PASSWORD, "Password", errors.password, is_sending, |ui, id| {
            let style = ui.style_text_field(id).password();
            ui.text_input(style, &mut app.password, "8 characters or more")
                .invalid(errors.password.is_some());
        });
        write_field(ui, COUNTRY, "Country", errors.country, is_sending, |ui, id| {
            ui.select(id, &COUNTRIES, app.country, app.country_open)
                .invalid(errors.country.is_some());
        });
    });
    write_field(ui, MESSAGE, "Message", None, is_sending, |ui, id| {
        let message = ui.style_text_area(id).h(MESSAGE_HEIGHT);
        ui.text_input(message, &mut app.message, "Anything you want to add, up to 280 bytes");
    });
}

fn write_field(
    ui: &mut Ui,
    id: u64,
    label: &str,
    error: Option<&'static str>,
    is_sending: bool,
    write: impl FnOnce(&mut Ui, u64),
) {
    let id = if is_sending { DISABLED_ID } else { id };
    let column = Style::new().grow_w(1).gap(6);
    ui.container(column, |ui| {
        ui.label_for(id, label);
        write(ui, id);
        if let Some(error) = error {
            ui.text(Style::new().text_color(ui.palette.danger), error);
        }
    });
}

fn write_choices(ui: &mut Ui, app: &App, errors: &Errors, is_sending: bool) {
    let enabled = |id| if is_sending { DISABLED_ID } else { id };
    ui.label("Plan");
    ui.container(ui.style_choice_group(), |ui| {
        for (index, plan) in PLANS.iter().enumerate() {
            let index = index as u32;
            ui.choice(enabled(item_id(PLAN_ID_NAME, index)), *plan, index == app.plan);
        }
    });
    ui.checkbox(enabled(NEWSLETTER), "Send me the newsletter", app.newsletter);
    ui.checkbox(enabled(TERMS), "I accept the terms", app.terms);
    if let Some(error) = errors.terms {
        ui.text(Style::new().text_color(ui.palette.danger), error);
    }
}

fn write_summary(ui: &mut Ui, app: &mut App) {
    let rows = Style::new().w(FORM_WIDTH).gap(8);
    ui.container(rows, |ui| {
        ui.banner(Tone::Success, "Thanks, the form was sent.", |_| {});
        write_summary_field(ui, "Name", SENT_NAME, &mut app.sent_name);
        write_summary_field(ui, "Email", SENT_EMAIL, &mut app.sent_email);
        write_summary_row(ui, "Plan", PLANS[app.sent_plan as usize]);
        write_summary_row(ui, "Forms sent", app.sent_count);
    });
}

fn write_summary_field(ui: &mut Ui, label: &str, id: u64, value: &mut TextBuffer<NAME_BYTES>) {
    ui.row(Style::new().expand_w().center_cross().gap(8), |ui| {
        ui.text(ui.style_text_muted().w(SUMMARY_KEY_WIDTH), label);
        ui.text_field(id, value, "").read_only();
    });
}

fn write_summary_row(ui: &mut Ui, label: &str, value: impl TextSource) {
    ui.row(Style::new().expand_w().gap(8), |ui| {
        let key_style = ui.style_text_muted().w(SUMMARY_KEY_WIDTH);
        ui.text(key_style, label);
        let value_style = Style::new().wrap().expand_w();
        ui.text(value_style, value);
    });
}

nak_main!(
    render,
    state: App = App {
        name: TextBuffer::new(),
        email: TextBuffer::new(),
        password: TextBuffer::new(),
        message: TextBuffer::new(),
        country: 0,
        country_open: false,
        plan: 0,
        terms: false,
        newsletter: false,
        shows_errors: false,
        focus_on: 0,
        sending_until: 0,
        sent_count: 0,
        sent_name: TextBuffer::new(),
        sent_email: TextBuffer::new(),
        sent_plan: 0,
    },
    title = "Form"
);
