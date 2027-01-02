//! The Supervisors' room page `/supervisor`: the entries the daemon keeps in `state.json`
//! (`supervision.room`), the open turn, and the two wordings for a room that cannot be read or is
//! not configured. The human writes through the guarded form of `POST /supervisor/say`.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::str::FromStr;

use crate::html::{Html, Markup};
use crate::when;
use agent_core::decide::turn::Phase;
use agent_core::ids::{RoomRequestId, SupervisorName};
use agent_core::local_time::Zone;
use agent_core::state::{RoomAuthor, RoomEntry, RoomId, RoomKind, State, Timestamp};
use agent_runtime::room_request_id;
use agent_runtime::store::Home;

mod room_questions;

/// The wording when no supervisor is configured, so there is no room to show.
pub(crate) const NO_SUPERVISORS: &str = "No supervisor is configured.";

/// The pages' wording when the daemon does not answer, so the room is neither shown nor writable.
pub(crate) const DAEMON_DOWN: &str = "The daemon does not answer: the room cannot be read or written now.";

/// What the page needs to render one view of the room.
pub(crate) struct View<'a> {
    /// The state the room is read from.
    state: &'a State,
    /// The zone the times are shown in.
    zone: Zone,
    /// The moment the view is built, for the times of the same local day.
    now: Option<Timestamp>,
    /// Whether supervisors are configured; a view of a home without them names it so.
    configured: bool,
    /// The configured supervisors, named by the write form as its recipients; empty when none are.
    supervisors: Vec<SupervisorName>,
    /// What each supervisor of the configuration runs, as `claude opus`, shown after its name; a supervisor missing
    /// from it is shown by its name alone.
    labels: BTreeMap<SupervisorName, String>,
    /// The teams' questions files, oldest first, shown among the entries at the time they were asked.
    questions: Vec<crate::questions::Row>,
}

impl<'a> View<'a> {
    /// A view of the room of `state`, shown in `zone`; `configured` decides the no-supervisors
    /// banner and shows the write form, `supervisors` lists the recipients the daemon knows.
    #[must_use]
    pub(crate) fn new(
        state: &'a State,
        zone: Zone,
        now: Option<Timestamp>,
        configured: bool,
        supervisors: Vec<SupervisorName>,
    ) -> Self {
        Self {
            state,
            zone,
            now,
            configured,
            supervisors,
            labels: BTreeMap::new(),
            questions: Vec::new(),
        }
    }

    /// The view with the teams' questions files `rows`, placed among the entries by when they were asked.
    #[must_use]
    pub(crate) fn with_questions(mut self, mut rows: Vec<crate::questions::Row>) -> Self {
        rows.sort_by_key(crate::questions::Row::asked_at);
        self.questions = rows;
        self
    }

    /// The view with `labels`, what each supervisor runs, shown after its name.
    #[must_use]
    pub(crate) fn with_labels(mut self, labels: BTreeMap<SupervisorName, String>) -> Self {
        self.labels = labels;
        self
    }

    /// The entries of the room, oldest first.
    fn entries(&self) -> &[RoomEntry] {
        self.state.room()
    }
}

/// The page: its heading, the no-supervisors banner, and the live list of the entries.
#[must_use]
pub(crate) fn page_markup(view: &View<'_>) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>").text("Supervisor").raw("</h1>");
    turn_and_room(&mut html, view);
    html.finish()
}

/// The outcome of rendering an incremental room fragment after a given entry id.
#[derive(Debug)]
pub(crate) enum RoomDelta {
    /// The cursor id was found and there are newer entries to append.
    Append(Markup),
    /// The cursor id is already the newest entry in the room: nothing to append.
    UpToDate,
    /// The cursor id is no longer retained in the room: send the whole room block to repair the page.
    Resync(Markup),
}

/// The live block: the same content as the page, rendered by `turn_and_room`, which carries the
/// write form inside its section — `hx-preserve` keeps the drafted text across the reloads.
#[must_use]
pub(crate) fn fragment_markup(view: &View<'_>) -> Markup {
    let mut html = Html::new();
    turn_and_room(&mut html, view);
    html.finish()
}

/// The incremental room fragment after `after`: only the newer entries in order, [`RoomDelta::UpToDate`]
/// when `after` is already the newest entry, or [`RoomDelta::Resync`] with the whole room when `after` is
/// no longer retained.
#[must_use]
pub(crate) fn fragment_after(view: &View<'_>, after: &RoomId) -> RoomDelta {
    let entries = view.entries();
    let Some(index) = entries.iter().position(|entry| entry.id == *after) else {
        return RoomDelta::Resync(fragment_markup(view));
    };
    let Some((older, newer)) = entries.split_at_checked(index.saturating_add(1)) else {
        return RoomDelta::UpToDate;
    };
    if newer.is_empty() {
        return RoomDelta::UpToDate;
    }
    let mut html = Html::new();
    for entry in newer {
        match room_questions::answer_action(entry) {
            Some(action) => room_questions::render_answer(&mut html, view, entry, &action),
            None => render_entry(&mut html, view, entry),
        }
    }
    for prior in older {
        if prior.kind != RoomKind::Message
            || !matches!(prior.from, RoomAuthor::Supervisor(_))
            || agent_core::room::choices(prior.text.as_str()).is_none()
        {
            continue;
        }
        let answered_in_newer = newer
            .iter()
            .any(|entry| matches!(entry.from, RoomAuthor::Human { .. }) && entry.reply_to.as_ref() == Some(&prior.id));
        if !answered_in_newer {
            continue;
        }
        let Some(reply) = human_reply_to(view, &prior.id) else {
            continue;
        };
        let first_line = reply.text.as_str().lines().next().unwrap_or_default().trim();
        choice_answered_oob(&mut html, &prior.id, first_line);
    }
    RoomDelta::Append(html.finish())
}

/// The open-turn live block alone, for `/fragment/supervisor-turn`.
#[must_use]
pub(crate) fn turn_fragment_markup(view: &View<'_>) -> Markup {
    let mut html = Html::new();
    turn_box(&mut html, view);
    html.finish()
}

/// The outage answer: the outage wording and, when supervisors are configured, the form live inside
/// the section that reloads itself, so the page is ready to write the moment the daemon is back.
#[must_use]
pub(crate) fn outage_section(configured: bool, supervisors: &[SupervisorName]) -> Markup {
    let mut html = Html::new();
    outage_section_open(&mut html);
    html.raw("<p class=\"empty\">");
    html.text(DAEMON_DOWN);
    html.raw("</p>");
    if configured {
        say_form_slot(&mut html, supervisors);
    }
    html.raw("</section>");
    html.finish()
}

/// The outage page: its heading and the live block that carries the outage wording and the form
/// when supervisors are configured.
#[must_use]
pub(crate) fn outage_page(configured: bool, supervisors: &[SupervisorName]) -> Markup {
    let mut html = Html::new();
    html.raw("<h1>").text("Supervisor").raw("</h1>");
    outage_section_open(&mut html);
    html.raw("<p class=\"empty\">");
    html.text(DAEMON_DOWN);
    html.raw("</p>");
    if configured {
        say_form_slot(&mut html, supervisors);
    }
    html.raw("</section>");
    html.finish()
}

/// The open tag of the outage live block: reloads whole on `sse:state` and `sse:tick` so recovery
/// over `agent.sock` does not wait for a `state.json` change.
fn outage_section_open(html: &mut Html) {
    html.raw(
        "<section id=\"supervisor-room\" hx-get=\"/fragment/supervisor-room\" \
         hx-trigger=\"sse:state, sse:tick\" hx-swap=\"outerHTML\">",
    );
}

/// The open tag of the room's live block: carries the newest entry id in `data-newest`, reloads only on
/// `sse:state` (never `sse:tick`), appends into `.room`, and disinherits `hx-target` and `hx-swap` so the
/// turn box, the write form and any future entry forms target themselves.
fn room_section_open(html: &mut Html, newest: Option<&RoomId>) {
    html.raw("<section id=\"supervisor-room\"");
    if let Some(id) = newest {
        html.raw(" data-newest=\"").attr(&id.to_string()).raw("\"");
    }
    html.raw(
        " hx-get=\"/fragment/supervisor-room\" hx-trigger=\"sse:state\" \
         hx-target=\"#supervisor-room .room\" hx-swap=\"beforeend\" \
         hx-disinherit=\"hx-target hx-swap\">",
    );
}

/// Deterministic 64-bit FNV-1a signature of the questions rows' identities and open/answered state,
/// rendered as 16 lowercase hex characters in `data-questions` on `.room`.
#[must_use]
pub(crate) fn questions_signature(view: &View<'_>) -> String {
    const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET_BASIS;
    let mut mix = |bytes: &[u8]| {
        for &byte in bytes {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(PRIME);
    };
    for row in &view.questions {
        mix(row.task().as_str().as_bytes());
        mix(&row.number().get().to_le_bytes());
        mix(&[u8::from(row.answered())]);
    }
    format!("{hash:016x}")
}

/// The open turn of the state, if any, and every entry of the room.
fn turn_and_room(html: &mut Html, view: &View<'_>) {
    let newest = view.entries().last().map(|entry| &entry.id);
    room_section_open(html, newest);
    if !view.configured {
        html.raw("<p class=\"empty\">").text(NO_SUPERVISORS).raw("</p>");
    }
    turn_box(html, view);
    html.raw("<div class=\"room\" data-questions=\"")
        .attr(&questions_signature(view))
        .raw("\">");
    let mut questions = view.questions.iter().peekable();
    for entry in view.entries() {
        while let Some(row) = questions.next_if(|row| row.asked_at() <= entry.at) {
            room_questions::render_question(html, view, row);
        }
        match room_questions::answer_action(entry) {
            Some(action) => room_questions::render_answer(html, view, entry, &action),
            None => render_entry(html, view, entry),
        }
    }
    for row in questions {
        room_questions::render_question(html, view, row);
    }
    html.raw("</div>");
    if view.configured {
        say_form_slot(html, &view.supervisors);
    }
    html.raw("</section>");
}

/// The separate live container for the open turn, which reloads whole on `sse:state` without redrawing `.room`.
fn turn_box(html: &mut Html, view: &View<'_>) {
    html.raw(
        "<div id=\"supervisor-turn-box\" hx-get=\"/fragment/supervisor-turn\" \
         hx-trigger=\"sse:state\" hx-target=\"this\" hx-swap=\"outerHTML\">",
    );
    open_turn(html, view);
    html.raw("</div>");
}

/// The state's open turn, which names whose part it is; the newest human entry's id in a `data-*`
/// attribute so a later item can compare it with what a supervisor answers. The daemon drops the
/// turn when it ends, so a retained `turn` entry never stands in for an open one.
fn open_turn(html: &mut Html, view: &View<'_>) {
    let Some(open) = view.state.room_turn() else {
        return;
    };
    html.raw("<div id=\"supervisor-turn\" data-id=\"")
        .attr(&open.latest().to_string())
        .raw("\"><h2>")
        .text("Turn")
        .raw("</h2><p class=\"room-meta\"><span class=\"from\">");
    supervisor_wording(html, view, open.current());
    html.raw("</span><span class=\"when\">");
    match open.phase() {
        Phase::Queued => {
            html.text("queued");
        }
        Phase::Running { started } => {
            html.text(&when::shown(view.zone, started, view.now));
        }
    }
    html.raw("</span></p><p>");
    let part = format!("{} answers", open.current());
    html.text(&part);
    html.raw("</p></div>");
}

/// One entry: a line of time, kind and author, then its text through the room renderer.
fn render_entry(html: &mut Html, view: &View<'_>, entry: &RoomEntry) {
    html.raw("<article class=\"room-entry\" data-kind=\"");
    attr_kind(html, entry.kind);
    html.raw("\" data-author=\"");
    attr_author(html, &entry.from);
    html.raw("\" data-id=\"");
    html.attr(&entry.id.to_string());
    html.raw("\"><p class=\"room-meta\"><span class=\"kind\">");
    text_kind(html, entry.kind);
    html.raw("</span> · <span class=\"from\">");
    author_wording(html, view, &entry.from);
    html.raw("</span> · <span class=\"when\">");
    html.text(&when::shown(view.zone, entry.at, view.now));
    html.raw("</span>");
    if let Some(reply_to) = &entry.reply_to {
        html.raw(" · <span class=\"in-reply\">in reply to ")
            .text(&reply_to.to_string())
            .raw("</span>");
    }
    if let Some(recipient) = &entry.to {
        html.raw(" · <span class=\"to\">to ")
            .text(recipient.supervisor().as_ref())
            .raw("</span>");
    }
    html.raw("</p>");
    html.trusted(&crate::markdown::render(entry.text.as_str()));
    render_choices(html, view, entry);
    html.raw("</article>");
}

/// First human entry in `view` that replies to `entry_id`, if any.
fn human_reply_to<'a>(view: &'a View<'_>, entry_id: &RoomId) -> Option<&'a RoomEntry> {
    view.entries()
        .iter()
        .find(|other| matches!(other.from, RoomAuthor::Human { .. }) && other.reply_to.as_ref() == Some(entry_id))
}

/// Renders either the one-click choice radio form or the `You chose …` summary under a supervisor's
/// `message` entry that ends with a valid `Choose one:` block.
fn render_choices(html: &mut Html, view: &View<'_>, entry: &RoomEntry) {
    if entry.kind != RoomKind::Message {
        return;
    }
    let RoomAuthor::Supervisor(supervisor) = &entry.from else {
        return;
    };
    let Some(choices) = agent_core::room::choices(entry.text.as_str()) else {
        return;
    };
    if let Some(reply) = human_reply_to(view, &entry.id) {
        let first_line = reply.text.as_str().lines().next().unwrap_or_default().trim();
        choice_answered(html, Some(&entry.id), first_line);
        return;
    }
    let request = room_request_id::fresh();
    choice_form(
        html,
        &ChoiceForm {
            entry_id: &entry.id,
            supervisor,
            choices: &choices,
            request: &request,
            selected: None,
            note: "",
        },
    );
}

/// Inputs for rendering a radio-button choice form under a supervisor's `Choose one:` entry.
#[derive(Debug)]
pub(crate) struct ChoiceForm<'a> {
    /// Room entry id being answered.
    pub(crate) entry_id: &'a RoomId,
    /// Target supervisor named in `to`.
    pub(crate) supervisor: &'a SupervisorName,
    /// Parsed choice options to render as radio buttons.
    pub(crate) choices: &'a agent_core::room::Choices,
    /// Request id carried in the hidden `request` input.
    pub(crate) request: &'a RoomRequestId,
    /// Previously selected choice line (`<letter>) <text>`), pre-checked when re-rendering after failure.
    pub(crate) selected: Option<&'a str>,
    /// Previously entered optional note, preserved when re-rendering after failure.
    pub(crate) note: &'a str,
}

/// Renders the radio-button choice form for a supervisor's `Choose one:` entry.
pub(crate) fn choice_form(html: &mut Html, form: &ChoiceForm<'_>) {
    html.raw("<form id=\"").attr(&choice_slot_id(form.entry_id)).raw(
        "\" class=\"choice-form\" method=\"post\" action=\"/supervisor/say\" \
             hx-post=\"/supervisor/say\" hx-swap=\"outerHTML\" hx-disabled-elt=\"find button\">",
    );
    html.raw("<input type=\"hidden\" name=\"to\" value=\"")
        .attr(form.supervisor.as_str())
        .raw("\">");
    html.raw("<input type=\"hidden\" name=\"reply_to\" value=\"")
        .attr(&form.entry_id.to_string())
        .raw("\">");
    html.raw("<input type=\"hidden\" name=\"request\" value=\"")
        .text(form.request.as_str())
        .raw("\">");
    html.raw("<fieldset><legend class=\"sr-only\">Choose one</legend>");
    for choice in form.choices.items() {
        let line = choice.line();
        html.raw("<label class=\"choice-option\"><input type=\"radio\" name=\"choice\" value=\"")
            .attr(&line)
            .raw("\"");
        if form.selected == Some(line.as_str()) {
            html.raw(" checked");
        }
        html.raw(" required><span>").text(&line).raw("</span></label>");
    }
    html.raw("</fieldset>");
    html.raw("<input type=\"text\" name=\"note\"");
    if !form.note.is_empty() {
        html.raw(" value=\"").attr(form.note).raw("\"");
    }
    html.raw(" placeholder=\"Optional note\" maxlength=\"4000\">");
    html.raw("<button type=\"submit\">Send</button><span class=\"sending\">Sending…</span></form>");
}

/// The stable DOM id for the choice slot under room entry `entry_id`.
fn choice_slot_id(entry_id: &RoomId) -> String {
    format!("choice-{entry_id}")
}

/// Renders the `You chose <first_line>` confirmation that replaces a choice form once answered.
pub(crate) fn choice_answered(html: &mut Html, entry_id: Option<&RoomId>, first_line: &str) {
    html.raw("<p");
    if let Some(id) = entry_id {
        html.raw(" id=\"").attr(&choice_slot_id(id)).raw("\"");
    }
    html.raw(" class=\"choice-answered\">")
        .text(&format!("You chose {first_line}"))
        .raw("</p>");
}

/// Renders an out-of-band `You chose <first_line>` update for `#choice-<entry_id>` so an
/// incremental append replaces only that prior entry's choice form without resyncing the room.
fn choice_answered_oob(html: &mut Html, entry_id: &RoomId, first_line: &str) {
    html.raw("<p id=\"")
        .attr(&choice_slot_id(entry_id))
        .raw("\" class=\"choice-answered\" hx-swap-oob=\"outerHTML\">")
        .text(&format!("You chose {first_line}"))
        .raw("</p>");
}

/// Renders a retry form for a choice post whose confirmation timed out, keeping the same request id
/// so a repeat send cannot write a second entry.
pub(crate) fn choice_retry_form(
    html: &mut Html,
    supervisor: Option<&SupervisorName>,
    reply_to: Option<&RoomId>,
    text: &str,
    request: &RoomRequestId,
) {
    html.raw("<form");
    if let Some(id) = reply_to {
        html.raw(" id=\"").attr(&choice_slot_id(id)).raw("\"");
    }
    html.raw(
        " class=\"choice-form\" method=\"post\" action=\"/supervisor/say\" \
         hx-post=\"/supervisor/say\" hx-swap=\"outerHTML\" hx-disabled-elt=\"find button\">",
    );
    if let Some(name) = supervisor {
        html.raw("<input type=\"hidden\" name=\"to\" value=\"")
            .attr(name.as_str())
            .raw("\">");
    }
    if let Some(id) = reply_to {
        html.raw("<input type=\"hidden\" name=\"reply_to\" value=\"")
            .attr(&id.to_string())
            .raw("\">");
    }
    html.raw("<input type=\"hidden\" name=\"request\" value=\"")
        .text(request.as_str())
        .raw("\">");
    html.raw("<input type=\"hidden\" name=\"text\" value=\"")
        .attr(text)
        .raw("\">");
    html.raw("<button type=\"submit\">Send again</button><span class=\"sending\">Sending…</span></form>");
}

/// The kind of `entry` as a trusted attribute value, snake case as the state writes it.
fn attr_kind(html: &mut Html, kind: RoomKind) {
    let (attr, _) = kind_words(kind);
    html.text(attr);
}

/// The kind of `entry` as the shown word: a message, an action, a turn.
fn text_kind(html: &mut Html, kind: RoomKind) {
    let (_, shown) = kind_words(kind);
    html.text(shown);
}

/// The state form and the shown form of a kind: `message`, `action`, `turn`.
const fn kind_words(kind: RoomKind) -> (&'static str, &'static str) {
    match kind {
        RoomKind::Message => ("message", "message"),
        RoomKind::Action => ("action", "action"),
        RoomKind::Turn => ("turn", "turn"),
    }
}

/// The author of `entry` as a trusted attribute value, in the state's `human[:login]`,
/// `supervisor:<name>` and `daemon` forms.
fn attr_author(html: &mut Html, author: &RoomAuthor) {
    let text: Cow<'_, str> = match author {
        RoomAuthor::Human { login: Some(login) } => format!("human:{login}").into(),
        RoomAuthor::Human { login: None } => "human".into(),
        RoomAuthor::Supervisor(name) => format!("supervisor:{name}").into(),
        RoomAuthor::Daemon => "daemon".into(),
    };
    html.attr(&text);
}

/// The author of `entry` as shown: the word, and the login or the supervisor's name where the state
/// carries one. Quoting the human inside a supervisor's text stays that supervisor's words.
fn author_wording(html: &mut Html, view: &View<'_>, author: &RoomAuthor) {
    match author {
        RoomAuthor::Human { login: Some(login) } => {
            html.text("human (");
            html.text(&login.to_string());
            html.raw(")");
        }
        RoomAuthor::Human { login: None } => {
            html.text("human");
        }
        RoomAuthor::Supervisor(name) => supervisor_wording(html, view, name),
        RoomAuthor::Daemon => {
            html.text("daemon");
        }
    }
}

/// A supervisor as shown: `supervisor <name>`, then what it runs in brackets when the configuration names it.
fn supervisor_wording(html: &mut Html, view: &View<'_>, name: &SupervisorName) {
    html.text("supervisor ");
    html.text(name.as_ref());
    if let Some(label) = view.labels.get(name) {
        html.text(&format!(" ({label})"));
    }
}

/// What each supervisor of `home`'s configuration runs, as `claude opus` (the CLI alone without a model). A
/// configuration that does not read names none: the room then shows the supervisors by name.
pub(crate) async fn labels(home: &Home) -> BTreeMap<SupervisorName, String> {
    let config = match agent_runtime::settings::Settings::load_config(home).await {
        Ok(config) => config,
        Err(error) => {
            // The labels only add to the names: without a configuration the room shows the names alone.
            tracing::debug!(error = %agent_runtime::process::error_chain(&error), "cannot read the supervisors' configuration for their labels");
            return BTreeMap::new();
        }
    };
    config
        .supervisors()
        .iter()
        .map(|(name, supervisor)| {
            let cli = supervisor.investigator.cli.as_str();
            let label = match &supervisor.investigator.model {
                Some(model) => format!("{cli} {}", model.as_str()),
                None => cli.to_owned(),
            };
            (name.clone(), label)
        })
        .collect()
}

/// The guarded write form, wrapped so that htmx keeps it with its draft across the live reloads of
/// its section: every reload of the room re-uses the element with this id.
pub(crate) fn say_form_slot(html: &mut Html, supervisors: &[SupervisorName]) {
    html.raw("<div id=\"supervisor-say-form\" hx-preserve=\"true\">");
    write_form(html, supervisors);
    html.raw("</div>");
}

/// The guarded write form, after the room inside the live section: every POST goes through the
/// answer form's middleware and its submit is an htmx post that swaps the form with the answer. It
/// names no recipient, so a post reaches every configured supervisor (the owner, 30.12: one
/// supervisor receives it when one is configured, all of them when there are more); the line above
/// the text names who that is now.
pub(crate) fn write_form(html: &mut Html, supervisors: &[SupervisorName]) {
    write_form_kept(html, supervisors, "", &room_request_id::fresh());
}

/// The write form again with the text and the request id of a send the daemon has not confirmed:
/// the post may still be taken, so a repeat answers the same order and cannot write it twice.
pub(crate) fn write_form_kept(html: &mut Html, supervisors: &[SupervisorName], text: &str, request: &RoomRequestId) {
    html.raw(
        "<form class=\"answer\" hx-post=\"/supervisor/say\" hx-swap=\"outerHTML\" hx-disabled-elt=\"find button\">",
    );
    html.raw("<p class=\"to\">To: all supervisors");
    let names: Vec<&str> = supervisors.iter().map(SupervisorName::as_str).collect();
    if !names.is_empty() {
        html.raw(" (").text(&names.join(", ")).raw(")");
    }
    html.raw("</p>");
    html.raw("<textarea name=\"text\" rows=\"4\" maxlength=\"16384\">");
    if !text.is_empty() {
        html.text(text);
    }
    html.raw("</textarea>");
    html.raw("<input type=\"hidden\" name=\"request\" value=\"");
    html.text(request.as_str());
    html.raw("\">");
    html.raw("<button type=\"submit\">Post to the room</button>");
    html.raw("<span class=\"sending\">Sending…</span></form>");
}

/// The configured supervisors, sorted, for the write form's recipients line. An unreadable home
/// names none: the post still goes to all supervisors the daemon knows.
pub(crate) async fn configured_names(home: &Home) -> Vec<SupervisorName> {
    let mut names = Vec::new();
    let mut read = match tokio::fs::read_dir(home.root().join(agent_runtime::control_tokens::SUPERVISORS_DIR)).await {
        Ok(read) => read,
        Err(error) => {
            // No directory names no supervisors; the daemon refuses an unknown name in any case.
            tracing::debug!(%error, "cannot read the supervisors directory for the write form");
            return names;
        }
    };
    loop {
        let entry = match read.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            // One unreadable directory entry must not hide the supervisors already listed; the
            // daemon refuses an unknown name in any case.
            Err(error) => {
                tracing::debug!(%error, "cannot read a name in the supervisors directory");
                break;
            }
        };
        // A directory name is ASCII in every real installation; an invalid one is skipped instead
        // of lossily renamed.
        let file_name = entry.file_name();
        let Ok(raw) = std::str::from_utf8(file_name.as_encoded_bytes()) else {
            continue;
        };
        if let Ok(name) = SupervisorName::from_str(raw) {
            names.push(name);
        }
    }
    names.sort();
    names
}
