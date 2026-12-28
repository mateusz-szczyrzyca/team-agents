//! The Supervisors' room page `/supervisor`: the entries the daemon keeps in `state.json`
//! (`supervision.room`), the open turn, and the two wordings for a room that cannot be read or is
//! not configured. The page only reads: the human writes through a later item's guarded form.

use std::borrow::Cow;

use crate::html::{Html, Markup};
use crate::when;
use agent_core::decide::turn::Phase;
use agent_core::local_time::Zone;
use agent_core::state::{RoomAuthor, RoomEntry, RoomKind, State, Timestamp};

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
}

impl<'a> View<'a> {
    /// A view of the room of `state`, shown in `zone`; `configured` decides the no-supervisors banner.
    #[must_use]
    pub(crate) fn new(state: &'a State, zone: Zone, now: Option<Timestamp>, configured: bool) -> Self {
        Self {
            state,
            zone,
            now,
            configured,
        }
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

/// The live block: the same content as the page's list, for the htmx reload on state changes.
#[must_use]
pub(crate) fn fragment_markup(view: &View<'_>) -> Markup {
    let mut html = Html::new();
    turn_and_room(&mut html, view);
    html.finish()
}

/// The outage answer: the outage wording lives inside the section that reloads itself, so a stopped
/// daemon is named on the page and the page recovers on its own when the daemon comes back — on a
/// full load and through htmx both.
#[must_use]
pub(crate) fn outage_section() -> Markup {
    let mut html = Html::new();
    live_section_open(&mut html);
    html.raw("<p class=\"empty\">");
    html.text(DAEMON_DOWN);
    html.raw("</p></section>");
    html.finish()
}

/// The outage page: its heading and the live block that carries the outage wording.
#[must_use]
pub(crate) fn outage_page() -> Markup {
    let mut html = Html::new();
    html.raw("<h1>").text("Supervisor").raw("</h1>");
    live_section_open(&mut html);
    html.raw("<p class=\"empty\">");
    html.text(DAEMON_DOWN);
    html.raw("</p></section>");
    html.finish()
}

/// The open tag of the live block, which reloads itself with `hx-get` like the other live blocks.
///
/// Both the room and the outage wording answer inside this block, so a page keeps its automatic
/// reload whatever the room looks like at the moment.
fn live_section_open(html: &mut Html) {
    html.raw(
        "<section id=\"supervisor-room\" hx-get=\"/fragment/supervisor-room\" \
         hx-trigger=\"sse:state, sse:tick\" hx-swap=\"outerHTML\">",
    );
}

/// The open turn of the state, if any, and every entry of the room.
fn turn_and_room(html: &mut Html, view: &View<'_>) {
    live_section_open(html);
    if !view.configured {
        html.raw("<p class=\"empty\">").text(NO_SUPERVISORS).raw("</p>");
    }
    open_turn(html, view);
    html.raw("<div class=\"room\">");
    for entry in view.entries() {
        render_entry(html, view, entry);
    }
    html.raw("</div></section>");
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
        .raw("</h2><p class=\"room-meta\"><span class=\"from\">supervisor ");
    html.text(open.current().as_str());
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
    html.raw("\"><p class=\"room-meta\"><span class=\"kind\">");
    text_kind(html, entry.kind);
    html.raw("</span> · <span class=\"from\">");
    author_wording(html, &entry.from);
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
    html.raw("</article>");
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
fn author_wording(html: &mut Html, author: &RoomAuthor) {
    match author {
        RoomAuthor::Human { login: Some(login) } => {
            html.text("human (");
            html.text(&login.to_string());
            html.raw(")");
        }
        RoomAuthor::Human { login: None } => {
            html.text("human");
        }
        RoomAuthor::Supervisor(name) => {
            html.text("supervisor ");
            html.text(name.as_ref());
        }
        RoomAuthor::Daemon => {
            html.text("daemon");
        }
    }
}
