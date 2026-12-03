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
})();
