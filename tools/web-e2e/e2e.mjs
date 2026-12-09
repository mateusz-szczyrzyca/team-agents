// Browser contracts for the dashboard, using only Node's built-in CDP WebSocket client.
import { spawn, spawnSync } from 'node:child_process';
import { once } from 'node:events';
import { copyFile, mkdtemp, mkdir, readFile, rm, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { resolve, join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

const chromium = spawnSync('chromium', ['--version'], { encoding: 'utf8', timeout: 5000 });
if (Number(process.versions.node.split('.')[0]) < 22 || chromium.error?.code === 'ENOENT') {
    console.error('missing prerequisite: node >= 22 and chromium are required');
    process.exitCode = 75;
} else {
    if (chromium.error || chromium.status !== 0) throw chromium.error ?? new Error(chromium.stderr);
    await main();
}

async function main() {
    const directory = await mkdtemp(join(tmpdir(), 'agent-web-e2e-'));
    const screenshots = resolve('build/web-e2e');
    const deadline = Date.now() + 110_000;
    const children = [];
    let socket;
    let failures = 0;
    // Poll observable conditions; no fixed sleeps stand in for browser readiness.
    async function until(probe, timeout = 5000) {
        const end = Math.min(deadline, Date.now() + timeout);
        do {
            if (await probe()) return;
            await delay(15);
        } while (Date.now() < end);
        throw new Error(`condition did not become true within ${timeout} ms`);
    }
    function start(command, args, options = {}) {
        const child = spawn(command, args, { stdio: ['ignore', 'ignore', 'pipe'], ...options });
        const state = { child, error: null, stderr: '', closed: false };
        state.done = new Promise(resolve => child.once('close', () => { state.closed = true; resolve(); }));
        child.on('error', error => { state.error = error; });
        child.stderr.on('data', data => { state.stderr = (state.stderr + data).slice(-16000); });
        children.push(state);
        return state;
    }
    function alive(state) {
        if (state.error) throw state.error;
        if (state.closed) throw new Error(`child exited: ${state.stderr}`);
    }
    async function check(name, test) {
        try { await test(); console.log(`ok ${name}`); }
        catch (error) { failures++; console.error(`FAIL ${name}: ${error.message}`); }
    }
    function assert(value, reason) { if (!value) throw new Error(reason); }
    try {
        await mkdir(screenshots, { recursive: true });
        const portProbe = createServer();
        portProbe.listen(0, '127.0.0.1');
        await once(portProbe, 'listening');
        const port = portProbe.address().port;
        await new Promise((resolve, reject) => portProbe.close(error => error ? reject(error) : resolve()));
        const origin = `http://127.0.0.1:${port}`;
        await writeFile(join(directory, 'agents.toml'), `[web]\nlisten = "127.0.0.1:${port}"\n\n[accounts.work]\nowner = "ann"\nmax_runs = 2\n[accounts.work.env]\nCLAUDE_CONFIG_DIR = "/secret/value"\n\n[agents.ann-claude-1]\ncli = "claude"\nmodel = "sonnet"\naccount = "work"\n\n[tiers]\nnormal = ["ann-claude-1"]\n`);
        // The teams fixture of the Rust tests: the crawl reaches /teams and the pages of its teams.
        await copyFile(resolve('crates/agent-web/tests/fixtures/state-teams.json'), join(directory, 'state.json'));
        // A delivery claim for the merged outcome, backed by another round that owns the same PR.
        const linkedState = JSON.parse(await readFile(join(directory, 'state.json'), 'utf8'));
        const linkedTeam = linkedState.teams[0];
        const mergedRound = linkedTeam.rounds[0];
        const mergedPr = linkedTeam.items[1].phase.completion.pr;
        const ownerRound = structuredClone(mergedRound);
        ownerRound.id = 'round-20261111-193001-a1b2';
        ownerRound.item = '1.1';
        linkedTeam.items[0].phase = structuredClone(linkedTeam.items[1].phase);
        linkedTeam.task_list = linkedTeam.task_list.replace('[x] 1.1', '[ ] 1.1');
        linkedTeam.rounds.push(ownerRound);
        mergedRound.delivery = structuredClone(mergedPr);
        // An answerable file for the answer-form check; its question remains open in the state.
        const answerQuestion = linkedState.teams[1].crew.member.questions[0];
        const answerDirectory = join(directory, 'tasks', linkedState.teams[1].crew.member.task);
        await mkdir(answerDirectory, { recursive: true });
        answerQuestion.file = join(answerDirectory, 'questions-1.md');
        await writeFile(answerQuestion.file, '## 1. Choose?\n\na) First\nb) Second\n\n**Recommended:** b) — Easier.\n\n**Verdict:**\n');
        await writeFile(join(directory, 'state.json'), JSON.stringify(linkedState));
        const linkedWorktree = join(directory, 'worktrees', linkedTeam.repo, linkedTeam.crew.coordinator.task);
        await mkdir(linkedWorktree, { recursive: true });
        for (const args of [
            ['init', '--quiet', linkedWorktree],
            ['-C', linkedWorktree, 'remote', 'add', 'origin', 'https://github.com/example/project.git'],
        ]) {
            const result = spawnSync('git', args, { encoding: 'utf8', timeout: 5000 });
            if (result.error || result.status !== 0) throw result.error ?? new Error(result.stderr);
        }
        // A long, unbroken bus message for each team of the fixture: /bus-logs must wrap it, not widen the page.
        await mkdir(join(directory, 'bus'), { recursive: true });
        const fixtureTeams = JSON.parse(await readFile(join(directory, 'state.json'), 'utf8')).teams.map(team => team.id);
        await writeFile(join(directory, 'bus', 'messages.jsonl'), fixtureTeams.map((team, index) => JSON.stringify({
            id: index + 1, ts: '2026-11-20 10:00:00', from: 'ann-claude-1', to: `team:${team}`, team, kind: 'chat',
            text: `${'a long message '.repeat(50)}${'unbroken'.repeat(60)}`,
        })).join('\n') + '\n');
        // The history of the fixture: the schema the repository pins and three records of the daemon log, one with a long
        // unbroken message that /demon-logs must wrap.
        const { DatabaseSync } = await import('node:sqlite');
        const history = new DatabaseSync(join(directory, 'history.db'));
        // The dump lists the shadow tables of the full-text index, which the virtual table creates itself.
        history.exec((await readFile(resolve('docs/history.schema.sql'), 'utf8')).split('\n').filter(line => !line.startsWith("CREATE TABLE 'history_search_")).join('\n'));
        const insertLog = history.prepare("INSERT INTO daemon_logs (id, first_at, at, level, module, event, team, task, message, fields, count, cut) VALUES (?, ?, ?, ?, 'agent::daemon', ?, ?, ?, ?, '{}', ?, '')");
        insertLog.run(1, '2026-11-20T10:00:00Z', '2026-11-20T10:00:00Z', 'info', 'daemon_started', null, null, 'the daemon started', 1);
        insertLog.run(2, '2026-11-20T10:01:00Z', '2026-11-20T10:03:00Z', 'warn', 'bus_down', fixtureTeams[0], null, 'the bus is down', 3);
        insertLog.run(3, '2026-11-20T10:04:00Z', '2026-11-20T10:04:00Z', 'error', 'state_save_failed', null, null, `${'a long message '.repeat(40)}${'unbroken'.repeat(60)}`, 1);
        // A running run with a command step, so / shows a command in current actions.
        const insertRun = history.prepare("INSERT INTO runs (run, team, task, at, agent, tier, cli, model, role, why, prompt, worktree, branch, cut) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'first_run', ?, ?, ?, '')");
        insertRun.run('run-20261111-193000-c001', fixtureTeams[0], 'task-20261111-193001-k3x9', '2026-11-20T10:05:00Z', 'ann-claude-1', 'normal', 'claude', null, 'coordinator', 'the prompt', '/tmp/a', 'agents/ann-claude-1/task');
        const insertStep = history.prepare("INSERT INTO steps (run, n, at, kind, text, cut) VALUES (?, ?, ?, 'command', ?, '')");
        insertStep.run('run-20261111-193000-c001', 1, '2026-11-20T10:06:00Z', 'ls -la');
        history.close();
        // The task log runs the `agent` beside the dashboard's binary. The fixture's history is not enough for the real
        // `agent log`, so the dashboard runs from a copy of its binary with a stand-in `agent` beside it that prints one
        // line of text and one line of markup.
        const binary = join(directory, 'bin');
        await mkdir(binary);
        await copyFile(resolve('target/debug/agent-web'), join(binary, 'agent-web'));
        await writeFile(join(binary, 'agent'), "#!/bin/sh\necho 'log line one'\necho '<b>x</b>'\n", { mode: 0o755 });
        let server = start(join(binary, 'agent-web'), ['serve'], {
            env: { ...process.env, AGENTS_HOME: directory },
        });
        await until(async () => {
            alive(server);
            try { return (await fetch(origin, { signal: AbortSignal.timeout(500) })).status === 200; }
            catch (error) { if (error.cause?.code === 'ECONNREFUSED') return false; throw error; }
        });
        const profile = join(directory, 'chromium');
        // Avoid desktop keyring prompts in this disposable, unattended profile.
        const browser = start('chromium', ['--headless=new', '--remote-debugging-port=0',
            '--remote-debugging-address=127.0.0.1', `--user-data-dir=${profile}`, '--no-first-run',
            '--no-default-browser-check', '--disable-background-networking', '--password-store=basic', 'about:blank']);
        let debuggingPort;
        await until(async () => {
            alive(browser);
            try { debuggingPort = (await readFile(join(profile, 'DevToolsActivePort'), 'utf8')).split('\n')[0]; return true; }
            catch (error) { if (error.code === 'ENOENT') return false; throw error; }
        });
        const targetResponse = await fetch(`http://127.0.0.1:${debuggingPort}/json/new?about:blank`, {
            method: 'PUT', signal: AbortSignal.timeout(3000),
        });
        assert(targetResponse.ok, 'cannot create CDP target');
        const target = await targetResponse.json();
        socket = new WebSocket(target.webSocketDebuggerUrl);
        await Promise.race([once(socket, 'open'), delay(3000).then(() => { throw new Error('CDP connection timed out'); })]);
        let sequence = 0;
        const pending = new Map();
        const browserErrors = [];
        socket.addEventListener('message', event => {
            const message = JSON.parse(event.data);
            if (message.method === 'Runtime.exceptionThrown') browserErrors.push(message.params.exceptionDetails.text);
            const call = pending.get(message.id);
            if (call) {
                pending.delete(message.id);
                clearTimeout(call.timer);
                if (message.error) call.reject(new Error(JSON.stringify(message.error)));
                else call.resolve(message.result);
            }
        });
        function send(method, params = {}) {
            if (Date.now() >= deadline) throw new Error('browser suite exceeded 110 seconds');
            return new Promise((resolve, reject) => {
                const id = ++sequence;
                const timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP timeout: ${method} ${JSON.stringify(params)}`)); }, 3000);
                pending.set(id, { resolve, reject, timer });
                socket.send(JSON.stringify({ id, method, params }));
            });
        }
        async function evaluate(expression) {
            const response = await send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
            if (response.exceptionDetails) throw new Error(JSON.stringify(response.exceptionDetails));
            return response.result.value;
        }
        async function navigate(path) {
            const url = `${origin}${path}`;
            const response = await send('Page.navigate', { url });
            assert(!response.errorText, response.errorText);
            await until(() => evaluate(`location.href === ${JSON.stringify(url)} && document.readyState === 'complete'`));
        }
        async function viewport(width, height, touch) {
            await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: touch });
            await send('Emulation.setTouchEmulationEnabled', { enabled: touch });
            await evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))');
        }
        async function tap(selector, touch = true) {
            const point = await evaluate(`(() => { const r = document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect(); return {x:r.x+r.width*${selector === '#menu-backdrop' ? '0.95' : '0.5'},y:r.y+r.height/2}; })()`);
            if (touch) {
                await send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [point] });
                await send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
            } else {
                await send('Input.dispatchMouseEvent', { type: 'mousePressed', ...point, button: 'left', clickCount: 1 });
                await send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...point, button: 'left', clickCount: 1 });
            }
        }
        await check('answer-form', async () => {
            await navigate('/questions');
            const form = await evaluate(`(() => {
                const form = document.querySelector('form.answer');
                const recommended = form?.querySelector('label.recommended input[type=radio]');
                const badge = form?.querySelector('.badge');
                return form && badge ? { checked: recommended?.checked, button: form.querySelector('button').textContent,
                    badge: getComputedStyle(badge).backgroundColor, body: getComputedStyle(document.body).backgroundColor } : null;
            })()`);
            assert(form?.checked, 'recommended radio is not checked');
            assert(form.button === 'Submit answer', `unexpected button text ${form.button}`);
            assert(form.badge !== form.body, 'recommendation badge has the body background');
        });
        await check('answer-form-styles', async () => {
            await navigate('/questions');
            const styles = await evaluate(`(() => {
                const form = document.querySelector('form.answer');
                const label = getComputedStyle(form.querySelector('label.recommended'));
                const text = form.querySelector('textarea');
                return { weight: Number(label.fontWeight), border: parseFloat(label.borderLeftWidth),
                    textarea: text.getBoundingClientRect().width, form: form.getBoundingClientRect().width,
                    button: form.querySelector('button').getBoundingClientRect().height,
                    badge: getComputedStyle(form.querySelector('.badge')).backgroundColor,
                    rem: parseFloat(getComputedStyle(document.documentElement).fontSize) };
            })()`);
            assert(styles.weight >= 600, `the recommended option is not bold: ${styles.weight}`);
            assert(styles.border > 0, 'the recommended option has no left border');
            assert(!/^rgba\(.*, 0\)$|^transparent$/.test(styles.badge), `the badge has no background: ${styles.badge}`);
            assert(styles.textarea >= styles.form - 1, `the text field is ${styles.textarea} px of ${styles.form}`);
            assert(styles.button >= 2.75 * styles.rem - .5, `the button is ${styles.button} px high`);
        });
        await check('answer-form-error', async () => {
            // The fixture allows no login, so the dashboard refuses the answer: its text must appear in the form.
            await navigate('/questions');
            const refusal = await evaluate(`(async () => {
                const form = document.querySelector('form.answer');
                const response = await fetch(form.getAttribute('hx-post'), { method: 'POST', body: new URLSearchParams(new FormData(form)) });
                const text = await response.text();
                form.requestSubmit();
                return { status: response.status, text };
            })()`);
            assert(refusal.status >= 400, `the answer was not refused: ${refusal.status}`);
            await until(async () => (await evaluate(`document.querySelector('form.answer p.error')?.textContent ?? ''`)) === refusal.text);
            const next = await evaluate(`document.querySelector('form.answer p.error').nextElementSibling?.tagName`);
            assert(next === 'BUTTON', `the message is not above the button: ${next}`);
        });
        await check('answer-form-dark-contrast', async () => {
            await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
            try {
                await navigate('/questions');
                const contrast = await evaluate(`(() => {
                    const badge = document.querySelector('form.answer .badge');
                    const style = getComputedStyle(badge);
                    const luminance = color => color.match(/[0-9.]+/g).slice(0, 3).map(Number)
                        .map(value => value / 255).map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4)
                        .reduce((sum, value, index) => sum + value * [.2126, .7152, .0722][index], 0);
                    const foreground = luminance(style.color), background = luminance(style.backgroundColor);
                    return (Math.max(foreground, background) + .05) / (Math.min(foreground, background) + .05);
                })()`);
                assert(contrast >= 4.5, `recommendation badge contrast is ${contrast}, expected at least 4.5`);
            } finally {
                await send('Emulation.setEmulatedMedia', { features: [] });
            }
        });
        await check('rounds-merged-link', async () => {
            await navigate('/rounds');
            const link = await evaluate(`(() => {
                const cell = document.querySelector('tr[data-round="${mergedRound.id}"] td[data-label="Outcome"]');
                const anchor = cell?.querySelector('a');
                return anchor ? { text: anchor.textContent, href: anchor.getAttribute('href') } : null;
            })()`);
            assert(link?.text === 'merged', 'merged outcome is not a link');
            assert(link.href === `https://github.com/example/project/pull/${mergedPr.number}`, `unexpected merged link ${link.href}`);
        });
        const hidden = `(() => { const menu=document.querySelector('#menu'); if(!menu) return false; const r=menu.getBoundingClientRect(); return r.right<=0 || r.left>=innerWidth; })()`;
        const visible = `(() => { const menu=document.querySelector('#menu'); if(!menu) return false; const r=menu.getBoundingClientRect(); return r.left>=0 && r.right<=innerWidth; })()`;
        const noScroll = 'document.documentElement.scrollWidth <= innerWidth';
        const expanded = `document.querySelector('#menu-toggle').getAttribute('aria-expanded') === 'true'`;
        await send('Page.enable');
        await send('Runtime.enable');
        // Navigation must keep working with the vendored htmx scripts unavailable.
        await send('Network.enable');
        await send('Network.setBlockedURLs', { urls: ['*/static/htmx.min.js*', '*/static/sse.js*'] });
        await viewport(390, 844, true);
        await navigate('/');
        const pages = new Set(['/']);
        const queue = ['/'];
        while (queue.length) {
            await navigate(queue.shift());
            const links = await evaluate(`[...document.querySelectorAll('a[href]')].map(a=>a.getAttribute('href')).filter(p=>p.startsWith('/')&&!p.startsWith('//'))`);
            for (const path of links) if (!pages.has(path)) { pages.add(path); queue.push(path); }
            assert(pages.size <= 100, 'crawler exceeded 100 pages');
        }
        await check('favicon', async () => {
            await navigate('/');
            const status = await evaluate(`(async () => {
                const link = document.querySelector('link[rel="icon"]');
                return link ? (await fetch(link.href)).status : null;
            })()`);
            assert(status === 200, `favicon returned ${status}`);
        });
        for (const [name, width, height, touch] of [
            ['phone-portrait', 390, 844, true], ['phone-landscape', 844, 390, true], ['desktop', 1280, 800, false],
        ]) {
            await viewport(width, height, touch);
            await navigate('/');
            await evaluate('localStorage.clear()');
            await navigate('/');
            await check(touch ? `${name}-menu-hidden` : 'desktop-menu-open', async () => {
                assert(await evaluate(touch ? hidden : visible), 'menu has wrong position');
                assert(await evaluate(`getComputedStyle(document.querySelector('#menu-toggle')).display ${touch ? '!==' : '==='} 'none'`), 'wrong hamburger visibility');
                if (!touch) assert(await evaluate(`[...document.querySelectorAll('#menu a .menu-label')].every((label) => getComputedStyle(label).display !== 'none')`), 'menu text hidden');
            });
            await check(`layout-content-in-viewport ${name}`, async () => {
                assert(await evaluate(`(() => { const main=document.querySelector('main').getBoundingClientRect(); const edge=document.querySelector('${touch ? '#top-bar' : '#menu'}').getBoundingClientRect(); return main.top < innerHeight && ${touch ? 'edge.top === 0' : 'edge.left === 0'}; })()`), 'hidden sprite occupies layout space');
            });
            await check(`demon-logs-rows ${name}`, async () => {
                await navigate('/demon-logs');
                const rows = await evaluate(`[...document.querySelectorAll('#log-rows tr[data-id]')].map(row => row.dataset.id + ':' + row.dataset.level + ':' + (row.getBoundingClientRect().height > 0))`);
                assert(rows.length >= 1, 'the page shows no row of the fixture history');
                assert(rows.join(',') === '3:error:true,2:warn:true,1:info:true', `unexpected rows ${rows}`);
                await navigate('/');
            });
            if (name === 'phone-portrait') {
                await check('phone-hamburger-opens', async () => {
                    assert(await evaluate("Boolean(document.querySelector('#menu-toggle'))"), 'hamburger missing');
                    await tap('#menu-toggle');
                    await until(() => evaluate(`(${visible}) && (${expanded})`), 500);
                    await tap('#menu-backdrop');
                    await until(() => evaluate(`(${hidden}) && !(${expanded})`), 500);
                    await tap('#menu-toggle');
                    await until(() => evaluate(expanded), 500);
                    await send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' });
                    await send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape' });
                    await until(() => evaluate(`(${hidden}) && !(${expanded})`), 500);
                    await tap('#menu-toggle');
                    await until(() => evaluate(visible), 500);
                    await evaluate(`document.querySelector('a[data-page="/teams"]').addEventListener('click', event => event.preventDefault(), {once:true})`);
                    await tap('a[data-page="/teams"]');
                    await until(() => evaluate(`(${hidden}) && !(${expanded})`), 500);
                    await tap('#menu-toggle');
                    await until(() => evaluate(visible), 500);
                    await tap('a[data-page="/teams"]');
                    await until(() => evaluate(`location.pathname === '/teams' && document.readyState === 'complete' && (${hidden})`));
                    await navigate('/');
                });
                await check('rotate-reflows', async () => {
                    for (const [w, h] of [[844, 390], [390, 844]]) {
                        await viewport(w, h, true);
                        assert(await evaluate(`(${hidden}) && (${noScroll})`), 'rotation exposes menu or horizontal overflow');
                    }
                });
            }
            if (!touch) {
                await check('desktop-menu-folds', async () => {
                    assert(await evaluate("Boolean(document.querySelector('#menu-fold'))"), 'fold button missing');
                    const before = await evaluate(`document.querySelector('#menu').getBoundingClientRect().width`);
                    await tap('#menu-fold', false);
                    await until(() => evaluate(`[...document.querySelectorAll('#menu a .menu-label')].every((label) => getComputedStyle(label).display === 'none')`), 500);
                    assert(await evaluate(`document.querySelector('#menu').getBoundingClientRect().width < ${before}`), 'menu did not become a rail');
                    assert(await evaluate(`document.querySelector('#menu a svg').getBoundingClientRect().width > 0`), 'rail icon hidden');
                    await navigate('/');
                    assert(await evaluate(`[...document.querySelectorAll('#menu a .menu-label')].every((label) => getComputedStyle(label).display === 'none')`), 'fold did not survive reload');
                    await tap('#menu-fold', false);
                });
            }
            for (const path of pages) {
                await navigate(path);
                await check(`no-horizontal-scroll ${name} ${path}`, async () => assert(await evaluate(noScroll), 'horizontal overflow'));
                const screenshot = await send('Page.captureScreenshot', { format: 'png' });
                await writeFile(join(screenshots, `${name}-${path === '/' ? 'dashboard' : path.slice(1).replaceAll('/', '-')}.png`), Buffer.from(screenshot.data, 'base64'));
            }
        }
        await check('dark-mode', async () => {
            await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
            const light = await evaluate('getComputedStyle(document.body).backgroundColor');
            await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
            assert(light !== await evaluate('getComputedStyle(document.body).backgroundColor'), 'background did not change');
        });
        await check('state-colours', async () => {
            const statePath = join(directory, 'state.json');
            const originalState = await readFile(statePath, 'utf8');
            const patched = JSON.parse(originalState);
            const queued = patched.teams[0]?.crew?.workers?.find(member => member.status === 'queued');
            assert(queued, 'fixture has no queued worker to mark failed');
            queued.status = 'failed';
            try {
                await writeFile(statePath, JSON.stringify(patched));
                for (const scheme of ['light', 'dark']) {
                    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
                    await navigate('/tasks');
                    const colours = await evaluate(`(() => {
                        const running = document.querySelector('[data-state-word="running"]');
                        const failed = document.querySelector('[data-state-word="failed"]');
                        return {
                            body: getComputedStyle(document.body).color,
                            running: running ? getComputedStyle(running).color : null,
                            failed: failed ? getComputedStyle(failed).color : null,
                        };
                    })()`);
                    assert(colours.running && colours.failed, `${scheme}: missing running or failed state word on /tasks`);
                    assert(colours.running !== colours.failed, `${scheme}: running and failed share colour ${colours.running}`);
                    assert(colours.running !== colours.body, `${scheme}: running matches body colour ${colours.body}`);
                    assert(colours.failed !== colours.body, `${scheme}: failed matches body colour ${colours.body}`);
                }
            } finally {
                await writeFile(statePath, originalState);
                await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
            }
        });
        await check('table-headers', async () => {
            for (const scheme of ['light', 'dark']) {
                await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
                try {
                    for (const path of ['/teams', '/']) {
                        await navigate(path);
                        const header = await evaluate(`(() => {
                            const cell = document.querySelector('thead th');
                            const data = cell && cell.closest('table').querySelector('tbody td');
                            if (!cell || !data) return null;
                            const style = getComputedStyle(cell);
                            return {
                                weight: Number(style.fontWeight),
                                background: style.backgroundColor,
                                dataBackground: getComputedStyle(data).backgroundColor,
                                color: style.color,
                            };
                        })()`);
                        assert(header, `${scheme} ${path}: no table with a header cell and a data cell`);
                        assert(header.weight >= 700, `${scheme} ${path}: header font-weight is ${header.weight}, expected at least 700`);
                        assert(header.background !== header.dataBackground, `${scheme} ${path}: header background ${header.background} equals the data background`);
                        const contrast = await evaluate(`(() => {
                            const luminance = color => color.match(/[0-9.]+/g).slice(0, 3).map(Number)
                                .map(value => value / 255).map(value => value <= .04045 ? value / 12.92 : ((value + .055) / 1.055) ** 2.4)
                                .reduce((sum, value, index) => sum + value * [.2126, .7152, .0722][index], 0);
                            const foreground = luminance(${JSON.stringify(header.color)}), background = luminance(${JSON.stringify(header.background)});
                            return (Math.max(foreground, background) + .05) / (Math.min(foreground, background) + .05);
                        })()`);
                        assert(contrast >= 4.5, `${scheme} ${path}: header contrast is ${contrast}, expected at least 4.5`);
                    }
                } finally {
                    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
                }
            }
        });
        await check('storage-disabled-menu-works', async () => {
            const script = await send('Page.addScriptToEvaluateOnNewDocument', { source: `Object.defineProperty(window, 'localStorage', {get() {throw new DOMException('storage disabled', 'SecurityError')}})` });
            await navigate('/');
            assert(await evaluate(visible), 'menu unavailable without storage');
            await tap('#menu-fold', false);
            assert(await evaluate(`[...document.querySelectorAll('#menu a .menu-label')].every((label) => getComputedStyle(label).display === 'none')`), 'fold unavailable without storage');
            await send('Page.removeScriptToEvaluateOnNewDocument', { identifier: script.identifier });
            await navigate('/');
        });
        await viewport(390, 844, true);
        await check('models-pages-show-the-agent-and-hide-env-values', async () => {
            await navigate('/models');
            assert(await evaluate(`Boolean(document.querySelector('tr[data-agent="ann-claude-1"] a[href="/model/ann-claude-1"]'))`), 'no row of the agent');
            await navigate('/model/ann-claude-1');
            assert(await evaluate(`['model-config','model-account','model-shifts','model-tasks','model-refusals'].every(id => document.getElementById(id))`), 'a section is missing');
            const page = await evaluate('document.documentElement.outerHTML');
            assert(page.includes('CLAUDE_CONFIG_DIR') && !page.includes('/secret/value'), 'env names only');
        });
        await check('phone-tables-become-cards', async () => {
            await evaluate(`document.querySelector('main').innerHTML='<table><thead><tr><th>Name</th></tr></thead><tbody><tr><td data-label="Name">Example</td></tr></tbody></table>'`);
            assert(await evaluate(`getComputedStyle(document.querySelector('tbody tr')).display === 'block' && getComputedStyle(document.querySelector('td'), '::before').content.includes('Name')`), 'table rows or labels are not cards');
        });
        await check('command-colours', async () => {
            await navigate('/');
            const code = await evaluate(`document.querySelector('code.command')?.outerHTML`);
            assert(code, 'no code.command on /');
            for (const scheme of ['light', 'dark']) {
                await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
                const color = await evaluate(`getComputedStyle(document.querySelector('code.command')).color`);
                const bg = await evaluate(`getComputedStyle(document.querySelector('code.command')).backgroundColor`);
                const font = await evaluate(`getComputedStyle(document.querySelector('code.command')).fontFamily`);
                assert(color === 'rgb(255, 255, 255)', `${scheme}: color is ${color}, expected rgb(255, 255, 255)`);
                assert(bg === 'rgb(0, 0, 0)', `${scheme}: background-color is ${bg}, expected rgb(0, 0, 0)`);
                assert(font.includes('monospace'), `${scheme}: font-family is ${font}, expected monospace`);
            }
        });
        await check('menu-counts', async () => {
            await viewport(1280, 800, false);
            await navigate('/');
            const tasksCount = await evaluate(`document.getElementById('count-tasks')?.textContent`);
            assert(Number(tasksCount) > 0, `expected positive Tasks badge count, got ${tasksCount}`);
            for (const scheme of ['light', 'dark']) {
                await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
                const bg = await evaluate(`getComputedStyle(document.getElementById('count-tasks')).backgroundColor`);
                const color = await evaluate(`getComputedStyle(document.getElementById('count-tasks')).color`);
                const qBg = await evaluate(`getComputedStyle(document.getElementById('questions-badge')).backgroundColor`);
                assert(bg === 'rgb(29, 78, 216)', `${scheme}: count-tasks background is ${bg}, expected rgb(29, 78, 216)`);
                assert(color === 'rgb(255, 255, 255)', `${scheme}: count-tasks color is ${color}, expected rgb(255, 255, 255)`);
                assert(qBg === 'rgb(185, 28, 28)', `${scheme}: questions-badge background is ${qBg}, expected rgb(185, 28, 28)`);
            }
            // The checks after this one run in the light scheme, as they did before it.
            await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
            await tap('#menu-fold', false);
            await until(() => evaluate(`[...document.querySelectorAll('#menu a .menu-label')].every((label) => getComputedStyle(label).display === 'none')`), 500);
            const foldedRect = await evaluate(`(() => { const r = document.getElementById('count-tasks').getBoundingClientRect(); return {w: r.width, h: r.height}; })()`);
            assert(foldedRect.w > 0 && foldedRect.h > 0, 'count-tasks badge hidden when menu is folded');
            await tap('#menu-fold', false);
        });
        await check('gauges', async () => {
            await viewport(1280, 800, false);
            await navigate('/');
            const gauges = await evaluate(`[...document.querySelectorAll('#gauges .gauge')].map((gauge) => ({ page: gauge.dataset.gauge, top: Math.round(gauge.getBoundingClientRect().top), svg: Boolean(gauge.querySelector('svg')) }))`);
            assert(gauges.length === 5, `expected five gauges, got ${JSON.stringify(gauges)}`);
            assert(gauges.map((gauge) => gauge.page).join() === 'rounds,teams,tasks,models,worktrees', `gauge order ${JSON.stringify(gauges)}`);
            assert(gauges.every((gauge) => gauge.svg), `a gauge without svg: ${JSON.stringify(gauges)}`);
            assert(new Set(gauges.map((gauge) => gauge.top)).size === 1, `gauges not in one row: ${JSON.stringify(gauges)}`);
            const stroke = await evaluate(`getComputedStyle(document.querySelector('#gauges .gauge-arc')).stroke`);
            assert(stroke === 'rgb(29, 78, 216)', `arc stroke is ${stroke}, expected rgb(29, 78, 216)`);
        });
        await check('teams-items-link', async () => {
            await navigate('/teams');
            const selector = 'td[data-label="Items"] a[href$="#items"]';
            const href = await evaluate(`document.querySelector(${JSON.stringify(selector)})?.getAttribute('href')`);
            assert(href && href.startsWith('/team/') && href.endsWith('#items'), `unexpected item count link: ${href}`);
            await evaluate(`document.querySelector(${JSON.stringify(selector)}).scrollIntoView({ block: 'center' })`);
            await tap(selector);
            const targetPath = href.slice(0, -'#items'.length);
            await until(() => evaluate(`location.pathname === ${JSON.stringify(targetPath)} && location.hash === '#items' && document.readyState === 'complete' && Boolean(document.querySelector('table#items'))`));
        });
        await check('task-about-above-facts', async () => {
            try {
                for (const scheme of ['light', 'dark']) {
                    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
                    await navigate('/task/task-20261111-193001-k3x9');
                    const shown = await evaluate(`(() => {
                        const desc = document.querySelector('#about .short-desc');
                        const fact = document.querySelector('#task-facts dt');
                        if (!desc || !fact) return null;
                        const box = desc.getBoundingClientRect();
                        return {
                            text: desc.textContent.trim(),
                            above: box.bottom <= fact.getBoundingClientRect().top,
                            visible: box.width > 0 && box.height > 0,
                            colour: getComputedStyle(desc).color,
                            background: getComputedStyle(document.body).backgroundColor,
                        };
                    })()`);
                    assert(shown, `${scheme}: the task page has no short description or no facts`);
                    assert(shown.text.length > 0 && shown.visible, `${scheme}: the short description is empty or hidden`);
                    assert(shown.above, `${scheme}: the short description is not above the facts`);
                    assert(shown.colour !== shown.background, `${scheme}: the short description has the colour of the page ${shown.colour}`);
                }
            } finally {
                await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
            }
        });
        await check('team-item-link', async () => {
            await navigate('/team/team-20261111-193000-a1b2');
            const selector = '#items tbody td[data-label="Item"] a';
            const href = await evaluate(`document.querySelector(${JSON.stringify(selector)})?.getAttribute('href')`);
            assert(href && (href.startsWith('/task/') || href.startsWith('/round/')), `unexpected item link: ${href}`);
            const response = await fetch(`${origin}${href}`, { signal: AbortSignal.timeout(5000) });
            assert(response.status === 200, `item link destination answered ${response.status}`);
        });
        // The live checks need the vendored scripts back: the block above ends with this call.
        await send('Network.setBlockedURLs', { urls: [] });
        for (const scheme of ['light', 'dark']) {
            await check(`stats-${scheme}-hover`, async () => {
                await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
                await viewport(1280, 800, false);
                await navigate('/stats?days=all');
                assert(await evaluate(`document.querySelectorAll('svg.stats-plot').length === 2`), 'expected two charts');
                const point = await evaluate(`(() => {
                    const dot = document.querySelector('#stats-characters circle');
                    const box = dot.getBoundingClientRect();
                    return {x: box.x + box.width / 2, y: box.y + box.height / 2};
                })()`);
                await send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...point });
                await until(() => evaluate(`!document.querySelector('#stats-characters .stats-tooltip').hidden`));
                const text = await evaluate(`document.querySelector('#stats-characters .stats-tooltip').textContent`);
                assert(text.includes('2026-11-20') && text.includes('coordinator') && text.includes('1 run'), `unexpected tooltip: ${text}`);
                assert(browserErrors.length === 0, `browser errors: ${browserErrors.join('; ')}`);
                const screenshot = await send('Page.captureScreenshot', { format: 'png' });
                await writeFile(join(screenshots, `stats-${scheme}-hover.png`), Buffer.from(screenshot.data, 'base64'));
            });
        }
        for (const scheme of ['light', 'dark']) {
            await check(`stats-models-${scheme}`, async () => {
                await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
                await viewport(1280, 800, false);
                await navigate('/stats?days=all');
                assert(await evaluate(`(() => {
                    const section = document.querySelector('#stats-models');
                    return section && (section.querySelectorAll('table.profile-table').length === 4 || section.textContent.includes('No runs in this range.'));
                })()`), 'expected four model tables or the empty range message');
                assert(browserErrors.length === 0, `browser errors: ${browserErrors.join('; ')}`);
                const screenshot = await send('Page.captureScreenshot', { format: 'png' });
                await writeFile(join(screenshots, `stats-models-${scheme}.png`), Buffer.from(screenshot.data, 'base64'));
            });
        }
        await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
        await check('stats-section-card-hover', async () => {
            await navigate('/stats?days=all');
            assert(await evaluate(`document.querySelectorAll('.stats-card').length > 0`), 'expected a section card');
            const point = await evaluate(`(() => {
                const dot = document.querySelector('#stats-section-1-characters circle');
                dot.scrollIntoView({ block: 'center' });
                const box = dot.getBoundingClientRect();
                return {x: box.x + box.width / 2, y: box.y + box.height / 2};
            })()`);
            await send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...point });
            await until(() => evaluate(`!document.querySelector('#stats-section-1-characters .stats-tooltip').hidden`));
            const text = await evaluate(`document.querySelector('#stats-section-1-characters .stats-tooltip').textContent`);
            const name = await evaluate(`document.querySelector('#stats-section-1 h3').textContent`);
            assert(text.includes('2026-11-20') && text.includes(name) && text.includes('longest'), `unexpected tooltip: ${text}`);
            assert(browserErrors.length === 0, `browser errors: ${browserErrors.join('; ')}`);
        });
        for (const width of [1440, 1600]) {
            await check(`stats-section-card-side-by-side ${width}`, async () => {
                await viewport(width, 900, false);
                await navigate('/stats?days=all');
                // The fixture has one section, whose card fills the row: copies of it give the grid its columns.
                const tops = await evaluate(`(() => {
                    const cards = document.querySelector('.stats-cards');
                    const card = cards.querySelector('.stats-card');
                    for (let i = 0; i < 3; i++) cards.append(card.cloneNode(true));
                    return [
                        document.querySelector('#stats-section-1-characters').getBoundingClientRect().top,
                        document.querySelector('#stats-section-1-tokens').getBoundingClientRect().top,
                    ];
                })()`);
                assert(tops[0] === tops[1], `the charts of a card are stacked at ${width} px: tops ${tops.join(', ')}`);
            });
        }
        await check('stats-first-call-chart', async () => {
            await viewport(1280, 800, false);
            await navigate('/stats?days=all');
            const found = await evaluate(`({
                plots: document.querySelectorAll('svg.stats-usage-plot').length,
                width: document.querySelector('#stats-first-call-tokens').getBoundingClientRect().width,
                pair: document.querySelector('#stats-characters').getBoundingClientRect().width,
                title: document.querySelector('#stats-first-call-tokens-title').textContent,
            })`);
            assert(found.plots === 1, `expected one usage chart, found ${found.plots}`);
            assert(Math.abs(found.width - found.pair) < 1, `the usage chart is ${found.width} px wide, a chart of the pair ${found.pair} px`);
            assert(found.title.includes('as the CLIs reported them'), `unexpected title: ${found.title}`);
            assert(browserErrors.length === 0, `browser errors: ${browserErrors.join('; ')}`);
        });
        await check('stats-first-call-hover-without-values', async () => {
            // The fixture's run has no usage row: the chart has no series, and its hover must not deny the run.
            await viewport(1280, 800, false);
            await navigate('/stats?days=all');
            const point = await evaluate(`(() => {
                const svg = document.querySelector('#stats-first-call-tokens svg');
                svg.scrollIntoView({ block: 'center' });
                const box = svg.getBoundingClientRect();
                return {x: box.x + box.width / 2, y: box.y + box.height / 2};
            })()`);
            await send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...point });
            await until(() => evaluate(`!document.querySelector('#stats-first-call-tokens .stats-tooltip').hidden`));
            const text = await evaluate(`document.querySelector('#stats-first-call-tokens .stats-tooltip').textContent`);
            assert(/^\d{4}-\d{2}-\d{2}/.test(text) && text.includes('no reported value') && !text.includes('no runs'), `unexpected tooltip: ${text}`);
            assert(browserErrors.length === 0, `browser errors: ${browserErrors.join('; ')}`);
        });
        await check('stats-first-call-hover-with-values', async () => {
            // An own home, so the usage rows reach no other check: on 2026-11-21 three coordinator runs, two with a
            // reported value (30,000 and 40,000); on 2026-11-22 one coordinator run without a value.
            const home = join(directory, 'usage-home');
            await mkdir(home);
            const probe = createServer();
            probe.listen(0, '127.0.0.1');
            await once(probe, 'listening');
            const usagePort = probe.address().port;
            await new Promise((resolve, reject) => probe.close(error => error ? reject(error) : resolve()));
            const usageOrigin = `http://127.0.0.1:${usagePort}`;
            await writeFile(join(home, 'agents.toml'), `[web]\nlisten = "127.0.0.1:${usagePort}"\n`);
            await copyFile(resolve('crates/agent-web/tests/fixtures/state-teams.json'), join(home, 'state.json'));
            const db = new DatabaseSync(join(home, 'history.db'));
            db.exec((await readFile(resolve('docs/history.schema.sql'), 'utf8')).split('\n').filter(line => !line.startsWith("CREATE TABLE 'history_search_")).join('\n'));
            const run = db.prepare("INSERT INTO runs (run, team, task, at, agent, tier, cli, model, role, why, prompt, worktree, branch, cut) VALUES (?, ?, 'task-20261111-193001-k3x9', ?, 'ann-claude-1', 'normal', 'claude', null, 'coordinator', 'first_run', 'the prompt', '/tmp/a', 'agents/ann-claude-1/task', '')");
            const usage = db.prepare('INSERT INTO run_usage (run, first_context) VALUES (?, ?)');
            const runs = [
                ['run-20261121-100000-u001', '2026-11-21T10:00:00Z', 30000],
                ['run-20261121-110000-u002', '2026-11-21T11:00:00Z', 40000],
                ['run-20261121-120000-u003', '2026-11-21T12:00:00Z', null],
                ['run-20261122-100000-u004', '2026-11-22T10:00:00Z', null],
            ];
            for (const [id, at, tokens] of runs) {
                run.run(id, fixtureTeams[0], at);
                if (tokens !== null) usage.run(id, tokens);
            }
            db.close();
            const usageServer = start(join(binary, 'agent-web'), ['serve'], { env: { ...process.env, AGENTS_HOME: home } });
            await until(async () => {
                alive(usageServer);
                try { return (await fetch(usageOrigin, { signal: AbortSignal.timeout(500) })).status === 200; }
                catch (error) { if (error.cause?.code === 'ECONNREFUSED') return false; throw error; }
            });
            await viewport(1280, 800, false);
            const url = `${usageOrigin}/stats?days=all`;
            const response = await send('Page.navigate', { url });
            assert(!response.errorText, response.errorText);
            await until(() => evaluate(`location.href === ${JSON.stringify(url)} && document.readyState === 'complete'`));
            // Hovers the day at `index` of the chart's days and returns the tooltip's text.
            const hover = async index => {
                const point = await evaluate(`(() => {
                    const svg = document.querySelector('#stats-first-call-tokens svg');
                    svg.scrollIntoView({ block: 'center' });
                    const days = svg.dataset.days.split(',').length;
                    const point = svg.createSVGPoint();
                    point.x = days === 1 ? 336 : 52 + ${index} * 568 / (days - 1);
                    point.y = 120;
                    const screen = point.matrixTransform(svg.getScreenCTM());
                    return {x: screen.x, y: screen.y};
                })()`);
                await send('Input.dispatchMouseEvent', { type: 'mouseMoved', ...point });
                await until(() => evaluate(`!document.querySelector('#stats-first-call-tokens .stats-tooltip').hidden`));
                return evaluate(`document.querySelector('#stats-first-call-tokens .stats-tooltip').textContent`);
            };
            const reported = await hover(0);
            assert(reported.startsWith('2026-11-21') && reported.includes('coordinator: 35000; 2 of 3 runs'), `unexpected tooltip: ${reported}`);
            const missing = await hover(1);
            assert(missing.startsWith('2026-11-22') && missing.includes('coordinator: no reported value'), `unexpected tooltip: ${missing}`);
            assert(browserErrors.length === 0, `browser errors: ${browserErrors.join('; ')}`);
            await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 0, y: 0 });
            usageServer.child.kill('SIGTERM');
            await usageServer.done;
        });
        await check('live-dot-green', async () => {
            await navigate('/');
            await until(() => evaluate(`document.getElementById('live')?.dataset.live === 'on'`), 5000);
        });
        await check('live-reconnects', async () => {
            // The server stops and starts again on the same port: the dot goes grey, then green again.
            server.child.kill('SIGTERM');
            await server.done;
            await until(() => evaluate(`document.getElementById('live')?.dataset.live === 'off'`), 5000);
            server = start(join(binary, 'agent-web'), ['serve'], {
                env: { ...process.env, AGENTS_HOME: directory },
            });
            await until(() => evaluate(`document.getElementById('live')?.dataset.live === 'on'`), 10000);
        });
        await check('task-log-fold', async () => {
            await navigate('/task/task-20261111-193001-k3x9');
            // The fold reads nothing until it is opened: its box is empty.
            assert(await evaluate(`document.querySelector('#log pre').textContent === ''`), 'the log is read before the fold is opened');
            await evaluate(`document.querySelector('#log details').open = true`);
            await until(() => evaluate(`document.querySelector('#log pre').textContent.trim() !== ''`), 10000);
            const text = await evaluate(`document.querySelector('#log pre').textContent`);
            assert(!text.includes('the log stream is closed'), `the log did not run: ${text}`);
            assert(await evaluate(`document.querySelectorAll('#log pre b').length === 0`), 'a log line is shown as HTML');
            assert(text.includes('log line one') && text.includes('<b>x</b>'), `the log lines are not shown as text: ${text}`);
        });
        await check('no-browser-exceptions', async () => assert(browserErrors.length === 0, browserErrors.join('; ')));
    } catch (error) {
        failures++;
        console.error(`FAIL runner: ${error.stack}`);
        for (const state of children) console.error(state.stderr);
    } finally {
        if (socket) socket.close();
        for (const state of children.reverse()) {
            if (!state.closed) {
                state.child.kill('SIGTERM');
                await Promise.race([state.done, delay(1500)]);
                if (!state.closed) { state.child.kill('SIGKILL'); await state.done; }
            }
        }
        await rm(directory, { recursive: true, force: true });
    }
    if (failures) process.exitCode = 1;
}
