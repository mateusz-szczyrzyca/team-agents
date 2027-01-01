// Navigation stays usable when htmx or browser storage is unavailable.
(() => {
    const root = document.documentElement;
    const toggle = document.getElementById('menu-toggle');
    const fold = document.getElementById('menu-fold');
    const wide = window.matchMedia('(min-width: 1024px)');
    const preference = 'agent-web.menu-folded';
    let folded = false;
    try {
        folded = localStorage.getItem(preference) === 'true';
    } catch (error) {
        console.warn('Cannot read the navigation preference; using the open menu', error);
    }
    function renderFold() {
        root.dataset.menuFolded = String(folded);
        fold.setAttribute('aria-expanded', String(!folded));
        fold.setAttribute('aria-label', folded ? 'Expand navigation' : 'Fold navigation');
        fold.textContent = folded ? '»' : '«';
    }
    function setOpen(open) {
        root.dataset.menuOpen = String(open);
        toggle.setAttribute('aria-expanded', String(open));
        toggle.setAttribute('aria-label', open ? 'Close navigation' : 'Open navigation');
    }
    renderFold();
    setOpen(false);
    fold.addEventListener('click', () => {
        folded = !folded;
        renderFold();
        try {
            localStorage.setItem(preference, String(folded));
        } catch (error) {
            console.warn('Cannot save the navigation preference; keeping this page usable', error);
        }
    });
    toggle.addEventListener('click', () => setOpen(root.dataset.menuOpen !== 'true'));
    document.getElementById('menu-backdrop').addEventListener('click', () => setOpen(false));
    document.getElementById('menu').addEventListener('click', event => {
        if (event.target.closest('a')) setOpen(false);
    });
    document.addEventListener('keydown', event => {
        if (event.key === 'Escape' && root.dataset.menuOpen === 'true') {
            setOpen(false);
            toggle.focus();
        }
    });
    wide.addEventListener('change', () => setOpen(false));
    // The live dot: green while the server-sent events stream is open, grey and "reconnecting" otherwise.
    const live = document.getElementById('live');
    const setLive = on => { live.dataset.live = on ? 'on' : 'off'; };
    document.addEventListener('htmx:sseOpen', () => setLive(true));
    document.addEventListener('htmx:sseError', () => setLive(false));
    document.addEventListener('htmx:sseClose', () => setLive(false));
    // htmx does not swap error answers: the refusal of an answer form (403, 409, 422, 503) is shown as text in the
    // form, above its button, and the form keeps what was chosen and typed.
    document.addEventListener('htmx:beforeSwap', event => {
        const form = event.detail.elt;
        const status = event.detail.xhr.status;
        if (!(form instanceof HTMLFormElement) || !form.classList.contains('answer') || status < 400) return;
        event.detail.shouldSwap = false;
        let message = form.querySelector(':scope > p.error');
        if (!message) {
            message = document.createElement('p');
            message.className = 'error';
            form.querySelector(':scope > button[type=submit]').before(message);
        }
        message.textContent = event.detail.xhr.responseText || `the dashboard answered ${status}`;
    });
    // The folded log of a task page: opening the fold starts the event stream of its URL and each line is appended as
    // text; closing it closes the stream. The view follows the newest line only while the reader is at the bottom.
    const logStreams = new Map();
    document.addEventListener('toggle', event => {
        const fold = event.target;
        if (!(fold instanceof HTMLDetailsElement) || !fold.dataset.log) return;
        if (fold.open) startLog(fold);
        else stopLog(fold);
    }, true);
    const startLog = fold => {
        const pre = fold.querySelector('pre');
        pre.textContent = '';
        const stream = new EventSource(fold.dataset.log);
        logStreams.set(fold, stream);
        stream.onmessage = event => appendLogLine(pre, event.data, false);
        // The `end` event is the last one: the stream is closed, so the browser does not start the log again.
        stream.addEventListener('end', event => {
            stopLog(fold);
            appendLogLine(pre, event.data, true);
        });
        // A stream the dashboard refused (503, 404) or that cannot be reached is closed by the browser and not retried.
        stream.onerror = () => {
            if (stream.readyState !== EventSource.CLOSED) return;
            stopLog(fold);
            appendLogLine(pre, 'the log stream is closed: refused by the dashboard or not reachable', true);
        };
    };
    const stopLog = fold => {
        const stream = logStreams.get(fold);
        if (!stream) return;
        stream.close();
        logStreams.delete(fold);
    };
    const appendLogLine = (pre, text, dimmed) => {
        const atBottom = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 4;
        const line = document.createElement('span');
        if (dimmed) line.className = 'log-end';
        line.textContent = text + '\n';
        pre.append(line);
        if (atBottom) pre.scrollTop = pre.scrollHeight;
    };
})();

// Chart values are server-provided data; hover content is assembled only from text nodes.
(() => {
    for (const svg of document.querySelectorAll('svg.stats-plot, svg.stats-section-plot, svg.stats-usage-plot')) {
        const canvas = svg.closest('.stats-canvas');
        const tooltip = canvas.querySelector('.stats-tooltip');
        const crosshair = svg.querySelector('.stats-crosshair');
        const days = svg.dataset.days.split(',');
        // A role with runs but no reported tokens on a day has no dot either: say what is missing.
        const empty = svg.classList.contains('stats-usage-plot') ? 'no reported value' : 'no runs';
        // Values are kept per series group, so two series with the same name cannot mix.
        const series = Array.from(svg.querySelectorAll('g[data-series]'), group => ({
            name: group.dataset.series,
            days: new Map(Array.from(group.querySelectorAll('circle[data-day]'), dot => [dot.dataset.day, dot.dataset])),
        }));
        svg.addEventListener('pointermove', event => {
            const matrix = svg.getScreenCTM();
            if (!matrix) return; // A detached chart has no screen coordinate system.
            const point = svg.createSVGPoint();
            point.x = event.clientX;
            point.y = event.clientY;
            const local = point.matrixTransform(matrix.inverse());
            const index = Math.max(0, Math.min(days.length - 1, Math.round((local.x - 52) / 568 * (days.length - 1))));
            const day = days[index];
            const x = days.length === 1 ? 336 : 52 + index * 568 / (days.length - 1);
            crosshair.setAttribute('x1', String(x));
            crosshair.setAttribute('x2', String(x));
            crosshair.removeAttribute('hidden');
            const entries = series.map(({ name, days: values }) => ({ role: name, data: values.get(day) }));
            entries.sort((a, b) => {
                if (!a.data) return b.data ? 1 : 0;
                if (!b.data) return -1;
                const av = BigInt(a.data.value), bv = BigInt(b.data.value);
                return av < bv ? 1 : av > bv ? -1 : 0;
            });
            const title = document.createElement('strong');
            title.textContent = day;
            tooltip.replaceChildren(title);
            for (const { role, data } of entries) {
                const line = document.createElement('div');
                // Reported tokens say how many of the runs had a value; "Other" folds several sections of different
                // runs: its value carries no runs or longest.
                const detail = !data || data.runs === undefined ? ''
                    : data.reported !== undefined ? `; ${data.reported} of ${data.runs} run${data.runs === '1' ? '' : 's'}`
                    : `; ${data.runs} run${data.runs === '1' ? '' : 's'}; longest ${data.longest}`;
                line.textContent = data ? `${role}: ${data.value}${detail}` : `${role}: ${empty}`;
                tooltip.append(line);
            }
            if (!entries.length) tooltip.append(document.createTextNode(` — ${empty}`));
            tooltip.hidden = false;
            tooltip.style.left = `${Math.max(4, Math.min(event.clientX - canvas.getBoundingClientRect().left + 12, canvas.clientWidth - tooltip.offsetWidth - 4))}px`;
        });
        svg.addEventListener('pointerleave', () => {
            crosshair.setAttribute('hidden', '');
            tooltip.hidden = true;
        });
    }
})();

// A menu badge reloads itself with `hx-trigger="load, sse:state"` and replaces itself, so the copy the server
// returns would fire its `load` again at once: every open page asked for the badges dozens of times a second and
// starved the live blocks (the room) over a slow link (30.12.2026). The returned copy keeps only the state
// trigger; the page's own first copy has loaded already.
document.addEventListener('htmx:beforeSwap', (event) => {
    const target = event.detail.target;
    const response = event.detail.serverResponse;
    if (typeof response === 'string' && target instanceof Element && target.matches('.count-badge, #questions-badge')) {
        event.detail.serverResponse = response.replace('hx-trigger="load, sse:state"', 'hx-trigger="sse:state"');
    }
});
// The Supervisor room reads from the oldest entry at the top to the newest at the bottom (owner 30.12): the page
// opens at the newest entry, each state event asks only for entries after the last `data-id` (or `data-newest`),
// and the view scrolls down only when entries were actually appended or the room resynced.
(() => {
    let newest = null;
    const lastEntryId = (section) => {
        const entries = section.querySelectorAll('.room [data-id]');
        const last = entries.length ? entries[entries.length - 1] : null;
        return (last && last.getAttribute('data-id')) || section.getAttribute('data-newest') || '';
    };
    const syncNewest = (section) => {
        const id = lastEntryId(section);
        if (id) section.setAttribute('data-newest', id);
        return id;
    };
    const scrollToBottom = (room) => {
        const form = document.getElementById('supervisor-say-form');
        const last = room.lastElementChild;
        (form || last || room).scrollIntoView({ block: 'end' });
    };
    const init = () => {
        const section = document.getElementById('supervisor-room');
        const room = section ? section.querySelector('.room') : null;
        if (!section || !room) return;
        newest = `${room.childElementCount}|${syncNewest(section)}`;
        scrollToBottom(room);
    };
    document.addEventListener('htmx:configRequest', (event) => {
        const elt = event.detail.elt;
        if (!(elt instanceof Element) || elt.id !== 'supervisor-room') return;
        const after = lastEntryId(elt);
        if (after) event.detail.parameters.after = after;
        const room = elt.querySelector('.room');
        const questions = room ? room.getAttribute('data-questions') : null;
        if (questions) event.detail.parameters.questions = questions;
    });
    document.addEventListener('htmx:afterSettle', (event) => {
        const target = event.detail.target;
        if (!(target instanceof Element)) return;
        const section = document.getElementById('supervisor-room');
        const room = section ? section.querySelector('.room') : null;
        if (!section || !room) return;
        if (target !== room && target !== section && target.id !== 'supervisor-room' && event.target !== section) return;
        const seen = `${room.childElementCount}|${syncNewest(section)}`;
        if (seen === newest) return;
        newest = seen;
        scrollToBottom(room);
    });
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init);
    else init();
})();
