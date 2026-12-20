#!/usr/bin/env node
'use strict';

// Network service card: state models, controls, the empty state every view
// yields to while the service is down, and the reload that reattaches views.

var assert = require('assert');
var fs = require('fs');
var path = require('path');
var vm = require('vm');

var dashboardRoot = path.join(__dirname, '..', '..', 'dashboard');
function read(relative) {
    return fs.readFileSync(path.join(dashboardRoot, relative), 'utf8');
}
function functionSource(source, name) {
    var start = source.indexOf('function ' + name + '(');
    assert.notStrictEqual(start, -1, name + ' must exist');
    var depth = 0;
    for (var index = source.indexOf('{', start); index < source.length; index++) {
        if (source[index] === '{') depth++;
        if (source[index] === '}' && --depth === 0) return source.slice(start, index + 1);
    }
    throw new Error('unterminated function ' + name);
}

var hostSource = read('static/js/host.js');
var stateSource = read('static/js/state.js');
var toastSource = read('static/js/toasts.js');
var html = read('index.html');
var viewsCss = read('static/css/11-network-app.css');
var shellSource = fs.readFileSync(path.join(__dirname, '..', '..', 'crates', 'ratspeak-shell', 'src', 'lib.rs'), 'utf8');
var relativeStart = stateSource.indexOf('window.RS.relativeTimeFrom = function');
var helpers = stateSource.slice(relativeStart, stateSource.indexOf('\n};\n', relativeStart) + 3) + '\n' +
    functionSource(stateSource, 'escapeHtml') + '\n' +
    functionSource(toastSource, 'toastDeveloperDetailsEnabled') + '\n' +
    functionSource(toastSource, 'toastErrorCopy');

function plain(value) { return JSON.parse(JSON.stringify(value)); }
function deferred() {
    var resolve, reject;
    var promise = new Promise(function(yes, no) { resolve = yes; reject = no; });
    return { promise: promise, resolve: resolve, reject: reject };
}
function flush() {
    return new Promise(function(resolve) { setImmediate(resolve); });
}
function element(action) {
    return {
        hidden: false, disabled: false, textContent: '', innerHTML: '',
        dataset: action ? { hostAction: action } : {},
        listeners: {},
        addEventListener: function(name, handler) { this.listeners[name] = handler; },
        closest: function(selector) {
            return selector === '[data-host-action]' && this.dataset.hostAction ? this : null;
        }
    };
}
function failure(code, message) {
    var error = new Error(message);
    error.code = code;
    return function() { return Promise.reject(error); };
}

function loadHost(responses) {
    var elements = {
        'host-card': element(),
        'host-card-meta': element(),
        'host-unlock-btn': element(),
        'host-restart-btn': element('restart'),
        'host-clients': element(),
        'host-clients-list': element(),
        'host-empty-title': element(),
        'host-empty-desc': element(),
        'host-empty-action': element('start'),
        'hw-unlock-overlay': Object.assign(element(), {
            removed: false,
            remove: function() { this.removed = true; delete elements['hw-unlock-overlay']; }
        })
    };
    var documentListeners = {};
    var harness = {
        elements: elements,
        responses: responses,
        invokes: [],
        listeners: {},
        confirms: [],
        confirmResult: true,
        toasts: [],
        unlocks: [],
        opened: [],
        timers: [],
        reloads: 0
    };
    var RS = {
        invoke: function(name) {
            harness.invokes.push(name);
            var response = harness.responses[name];
            if (typeof response === 'function') return response();
            return response === undefined ? Promise.resolve(null) : response;
        },
        listen: function(name, handler) {
            harness.listeners[name] = handler;
            return Promise.resolve(function() {});
        },
        openExternalUrl: function(url) {
            harness.opened.push(url);
            return Promise.resolve(true);
        }
    };
    var context = {
        RS: RS,
        window: { RS: RS, location: { reload: function() { harness.reloads++; } } },
        document: {
            body: { dataset: {} },
            getElementById: function(id) { return elements[id] || null; },
            addEventListener: function(name, handler) { documentListeners[name] = handler; }
        },
        rsConfirm: function(options) {
            harness.confirms.push(options);
            return Promise.resolve(harness.confirmResult);
        },
        showToast: function(message, tone) { harness.toasts.push([message, tone]); },
        showHwUnlock: function(hash, kind) { harness.unlocks.push([hash, kind]); },
        setTimeout: function(fn, ms) { harness.timers.push({ fn: fn, ms: ms, cleared: false }); return harness.timers.length; },
        clearTimeout: function(id) { if (harness.timers[id - 1]) harness.timers[id - 1].cleared = true; },
        RATSPEAK_DOWNLOAD_URL: 'https://releases.example'
    };
    vm.createContext(context);
    vm.runInContext(helpers, context, { filename: 'host-helpers.js' });
    vm.runInContext(hostSource, context, { filename: 'host.js' });
    harness.context = context;
    harness.click = function(target) { documentListeners.click({ target: target }); };
    return harness;
}

var READY = { state: 'ready', host_version: '1.0.31', identity: { locked: false, active: 'a1b2' } };
var never = function() { return new Promise(function() {}); };

async function main() {
    var models = loadHost({ host_state: never, host_clients: never });
    var c = models.context;
    assert.strictEqual(models.elements['host-card-meta'].textContent, 'Connecting…');
    assert.strictEqual(c.document.body.dataset.hostState, 'connecting',
        'views stay in place until the service reports a state');
    assert.deepStrictEqual(plain(c.normalizeHostState({ state: 'bogus', host_version: 3, blocked: 'x', identity: { locked: 'yes', active: 7 } })),
        { state: 'connecting', host_version: '', update: '', blocked: '', adopting: null, failure: null,
            can_quit_old: false, identity: { locked: false, active: '' } },
        'unknown or malformed fields must fail closed');
    assert.deepStrictEqual(plain(c.normalizeHostState(null)),
        { state: 'connecting', host_version: '', update: '', blocked: '', adopting: null, failure: null,
            can_quit_old: false, identity: null });

    var ready = c.hostStatusModel(c.normalizeHostState(READY), null);
    assert.deepStrictEqual(plain(ready), { tone: 'online', meta: 'Running · v1.0.31', actions: ['restart'], locked: false });
    assert.strictEqual(c.hostStatusModel(c.normalizeHostState(READY), null, '1.0.31').meta, 'Running · v1.0.31',
        'a host running this app\'s version needs nothing');
    assert.strictEqual(c.hostStatusModel(c.normalizeHostState(READY), null, '1.0.32').meta,
        'Running · v1.0.31 · Restart to update', 'a host left over from before an update says so');
    var locked = c.hostStatusModel(c.normalizeHostState({ state: 'ready', identity: { locked: true } }), null);
    assert.deepStrictEqual(plain(locked), {
        tone: 'warning', meta: 'Running · Identity locked', actions: ['unlock', 'restart'], locked: true
    }, 'a locked identity must be visible and unlockable from the card');
    var OLDER = { state: 'version_mismatch', message: 'Ratspeak Core 1.0.29 speaks API 0.1; this app needs 0.2', update: 'network' };
    var NEWER = { state: 'version_mismatch', message: 'Ratspeak Core 1.0.40 speaks API 0.3; this app needs 0.2', update: 'app' };
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState(OLDER), null)),
        { tone: 'warning', meta: 'Needs a restart', actions: ['restart'], locked: false },
        'an older service restarts into the one installed with this app');
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState(NEWER), null)),
        { tone: 'warning', meta: 'Needs an update', actions: [], locked: false },
        'a newer service is never restarted into an older copy');
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState({ state: 'version_mismatch', update: 'both' }), null)).actions, []);
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState({ state: 'absent' }), null)),
        { tone: 'offline', meta: 'Off', actions: [], locked: false });
    // Another copy owns the data (an earlier Ratspeak runs the network itself),
    // or the data is newer than this service: say so instead of "Stopped".
    var IN_USE = { state: 'absent', blocked: 'profile_in_use', can_quit_old: true };
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState(IN_USE), null)),
        { tone: 'warning', meta: 'Ratspeak 1.1 is still open', actions: [], locked: false });
    assert.deepStrictEqual(plain(c.hostEmptyStateModel(c.normalizeHostState(IN_USE))), {
        title: 'Ratspeak 1.1 is still open',
        description: 'Quit it to continue. It may still be running in the menu bar.',
        action: 'quit_old',
        label: 'Quit Ratspeak 1.1',
        busy: true
    }, 'd-old-open: it waits, and carries on by itself once 1.1 quits');
    var IN_TRAY = c.hostEmptyStateModel(c.normalizeHostState({ state: 'absent', blocked: 'profile_in_use' }));
    assert.deepStrictEqual([IN_TRAY.action, IN_TRAY.description],
        ['', 'Quit it to continue. It may still be running in the tray: choose Quit Ratspeak from its icon.'],
        'where the old app cannot be asked to quit, the line says where to quit it');
    // d-adopting: the one-time update's steps, done up to the current stage.
    var ADOPTING = c.normalizeHostState({ state: 'absent', blocked: 'adopting', adopting: { stage: 'update', bytes: 48 * 1024 * 1024 } });
    assert.deepStrictEqual(plain(c.hostStatusModel(ADOPTING, null)),
        { tone: 'progress', meta: 'Updating your data…', actions: [], locked: false });
    var adopting = c.hostEmptyStateModel(ADOPTING);
    assert.deepStrictEqual([adopting.title, adopting.description, adopting.action],
        ['Updating your data', 'This happens once and takes a moment.', '']);
    assert.deepStrictEqual(plain(adopting.steps), [
        { label: 'Save a copy of your 1.1 data', state: 'done', meta: '48 MB' },
        { label: 'Update messages and contacts', state: 'running', meta: '' },
        { label: 'Check everything', state: 'pending', meta: '' }
    ]);
    // d-adopt-failed: nothing changed; low disk says how much to free.
    var FAILED = c.normalizeHostState({ state: 'absent', blocked: 'adopt_failed',
        failure: { reason: 'adoption_failed', detail: 'the update could not finish (update): x' } });
    assert.deepStrictEqual(plain(c.hostEmptyStateModel(FAILED)), {
        title: 'Your data wasn’t changed',
        description: 'Ratspeak couldn’t finish updating it, so everything is as it was, and Ratspeak 1.1 can still open it.',
        action: 'start',
        label: 'Try again',
        secondary: 'copy_details',
        secondaryLabel: 'Copy details'
    });
    var SPACE = c.normalizeHostState({ state: 'absent', blocked: 'adopt_failed',
        failure: { reason: 'no_space', short_by: 120 * 1024 * 1024 } });
    assert.strictEqual(c.hostEmptyStateModel(SPACE).description, 'Free up 120 MB, then try again.');
    // Android: the data waits in Ratspeak, which no 1.1 can open.
    c.isAndroid = function() { return true; };
    assert.strictEqual(c.hostEmptyStateModel(FAILED).description,
        'Ratspeak Core couldn’t finish moving it, so everything is as it was and stays in Ratspeak.');
    assert.strictEqual(c.hostEmptyStateModel(SPACE).description, 'Free up 120 MB, then try again.');
    delete c.isAndroid;
    assert.deepStrictEqual(plain(c.hostStatusModel(SPACE, null)).actions, ['start']);
    // Android: a storage failure and a failed move each carry their copyable detail.
    var STORAGE = c.normalizeHostState({ state: 'absent', blocked: 'storage',
        failure: { reason: 'storage', detail: 'stage=storage kind=NotFound' } });
    assert.strictEqual(c.hostEmptyStateModel(STORAGE).secondary, 'copy_details');
    assert.strictEqual(c.hostEmptyStateModel(c.normalizeHostState({ state: 'absent', blocked: 'storage' })).secondary, '');
    var HANDOVER = c.normalizeHostState({ state: 'absent', blocked: 'handover',
        failure: { reason: 'handover', detail: 'stage=copy kind=IOException' } });
    assert.deepStrictEqual(plain(c.hostEmptyStateModel(HANDOVER)), {
        title: 'Your data is still in Ratspeak',
        description: 'Ratspeak Core couldn’t move it here, so nothing changed. Try again in a moment.',
        action: 'start',
        label: 'Try again',
        secondary: 'copy_details',
        secondaryLabel: 'Copy details'
    });
    assert.notStrictEqual(c.hostEmptyStateModel(HANDOVER).title, c.hostEmptyStateModel(STORAGE).title);
    // Android: a move in progress keeps Turn on disabled and says what it waits for.
    var MOVING = c.normalizeHostState({ state: 'absent', blocked: 'moving' });
    assert.deepStrictEqual(plain(c.hostStatusModel(MOVING, null)),
        { tone: 'progress', meta: 'Moving your data…', actions: [], locked: false });
    var moving = c.hostEmptyStateModel(MOVING);
    assert.strictEqual(moving.title, 'Moving your data');
    assert.strictEqual(moving.label, 'Moving…');
    assert.strictEqual(moving.disabled, true);
    // Android: an old Ratspeak holds the data; the network never starts empty.
    var UPDATE_FIRST = c.normalizeHostState({ state: 'absent', blocked: 'update_messenger' });
    assert.deepStrictEqual(plain(c.hostStatusModel(UPDATE_FIRST, null)),
        { tone: 'warning', meta: 'Update Ratspeak first', actions: ['start'], locked: false });
    assert.deepStrictEqual(plain(c.hostEmptyStateModel(UPDATE_FIRST)), {
        title: 'Update Ratspeak first',
        description: 'Ratspeak Core takes over your identities and messages from Ratspeak. ' +
            'Update Ratspeak, then try again.',
        action: 'start',
        label: 'Try again'
    });
    assert.strictEqual(c.hostEmptyStateModel(c.normalizeHostState({ state: 'absent', blocked: 'incomplete' })).description,
        'Part of the app is missing. Reinstall Ratspeak Core to continue.');
    var NEWER_DATA = c.normalizeHostState({ state: 'connecting', blocked: 'newer_database' });
    assert.strictEqual(c.hostStatusModel(NEWER_DATA, null).meta, 'Needs an update');
    assert.strictEqual(c.hostEmptyStateModel(NEWER_DATA).action, 'update',
        'a newer database is never started over; the update action opens the download');
    assert.strictEqual(c.hostStatusModel(c.normalizeHostState({ state: 'switching', identity: { locked: true } }), null).locked, false,
        'lock state is only reported by a ready service');
    assert.strictEqual(c.hostStatusModel(c.normalizeHostState({ state: 'switching' }), null).meta, 'Switching identity…');
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState({ state: 'starting', host_version: '1.0.31' }), null)),
        { tone: 'progress', meta: 'Starting…', actions: [], locked: false },
        'a starting service offers nothing until its runtime is up');
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState(READY), 'restart')),
        { tone: 'progress', meta: 'Restarting…', actions: [], locked: false },
        'controls disappear while an action is in flight');

    var stopped = c.hostEmptyStateModel(c.normalizeHostState({ state: 'absent' }));
    assert.strictEqual(stopped.action, 'start');
    assert.strictEqual(stopped.title, 'Ratspeak Core is off', '§15.2-2: off and on, as the tray and the foot say');
    assert.strictEqual(stopped.label, 'Turn on');
    // iOS without its VPN (declined at the prompt, or removed in Settings): Turn on asks again.
    var notAdded = c.hostEmptyStateModel(c.normalizeHostState({ state: 'absent', blocked: 'not_added' }));
    assert.deepStrictEqual(plain(notAdded), {
        title: 'Ratspeak Core is off',
        description: 'iOS needs to add Ratspeak Core’s VPN before it can connect. Tap Turn on, then choose Allow. Your browsing never goes through it.',
        action: 'start',
        label: 'Turn on'
    });
    assert.deepStrictEqual(plain(c.hostStatusModel(c.normalizeHostState({ state: 'absent', blocked: 'not_added' }), null)),
        { tone: 'offline', meta: 'Off', actions: ['start'], locked: false });
    // Ratspeak's offline host while Ratspeak Core is off: Core says off, and Turn on starts it.
    var offlineHost = c.normalizeHostState({ state: 'ready', offline: true, host_version: '1.0.0',
        identity: { locked: false, active: 'a'.repeat(32) } });
    assert.strictEqual(offlineHost.state, 'absent', 'the offline host is Core off');
    assert.strictEqual(offlineHost.blocked, 'stopped');
    assert.deepStrictEqual(plain(c.hostStatusModel(offlineHost, null)),
        { tone: 'offline', meta: 'Off', actions: ['start'], locked: false });
    var offlineEmpty = c.hostEmptyStateModel(offlineHost);
    assert.deepStrictEqual([offlineEmpty.title, offlineEmpty.action, offlineEmpty.label],
        ['Ratspeak Core is off', 'start', 'Turn on']);
    assert.strictEqual(c.normalizeHostState({ state: 'ready', offline: false }).state, 'ready');
    var older = c.hostEmptyStateModel(c.normalizeHostState(OLDER));
    assert.strictEqual(older.action, 'restart');
    assert.strictEqual(older.title, 'The network needs a restart');
    var newer = c.hostEmptyStateModel(c.normalizeHostState(NEWER));
    assert.deepStrictEqual([newer.title, newer.action, newer.label], ['Update Ratspeak Core', 'update', 'Get the update']);

    // Rendering follows the state, including the empty state's single action.
    var unreachable = loadHost({ host_state: failure('ipc_unavailable', 'no host'), host_clients: never });
    await flush();
    assert.strictEqual(unreachable.context.document.body.dataset.hostState, 'absent',
        'an unreachable service is presented as stopped');
    assert.strictEqual(unreachable.elements['host-card'].dataset.tone, 'offline');
    ['host-unlock-btn', 'host-restart-btn'].forEach(function(id) {
        assert.strictEqual(unreachable.elements[id].hidden, true, id + ' must be hidden while stopped');
    });
    assert.strictEqual(unreachable.elements['host-empty-action'].dataset.hostAction, 'start');
    assert.strictEqual(unreachable.elements['host-empty-action'].textContent, 'Turn on');
    unreachable.listeners.host_state(NEWER);
    assert.strictEqual(unreachable.elements['host-empty-title'].textContent, 'Update Ratspeak Core');
    assert.strictEqual(unreachable.elements['host-restart-btn'].hidden, true);
    unreachable.click(unreachable.elements['host-empty-action']);
    await flush();
    assert.deepStrictEqual(unreachable.opened, ['https://releases.example'], 'the update action opens the releases page');
    assert(unreachable.invokes.indexOf('host_restart') === -1, 'and never restarts the newer service');
    unreachable.listeners.host_state(OLDER);
    assert.strictEqual(unreachable.elements['host-empty-title'].textContent, 'The network needs a restart');
    assert.strictEqual(unreachable.elements['host-empty-action'].dataset.hostAction, 'restart');
    assert.strictEqual(unreachable.elements['host-restart-btn'].hidden, false);
    assert.strictEqual(unreachable.reloads, 0);
    unreachable.listeners.host_state(READY);
    assert.strictEqual(unreachable.reloads, 1, 'views reattach once the service is back');

    // Reload only when the service was lost, never for the first connect or a switch.
    var session = loadHost({ host_state: never, host_clients: never });
    session.listeners.host_state({ state: 'connecting' });
    session.listeners.host_state(READY);
    assert.strictEqual(session.reloads, 0, 'the first connect of a page load must not reload');
    session.listeners.host_state({ state: 'switching' });
    session.listeners.host_state(READY);
    assert.strictEqual(session.reloads, 0, 'an identity switch keeps the page');
    session.listeners.host_state({ state: 'connecting' });
    assert.strictEqual(session.context.document.body.dataset.hostState, 'connecting');
    session.listeners.host_state(READY);
    assert.strictEqual(session.reloads, 1, 'a reconnect after ready re-reads every view');

    // Views read while the runtime started hold nothing; they are re-read once.
    var cold = loadHost({ host_state: never, host_clients: never });
    cold.listeners.host_state({ state: 'connecting' });
    cold.listeners.host_state({ state: 'starting' });
    assert.strictEqual(cold.reloads, 0);
    cold.listeners.host_state(READY);
    assert.strictEqual(cold.reloads, 1, 'a page that met a starting runtime re-reads its views');

    // Unlocking in any app closes the PIN sheet and re-reads the identity.
    var locked = loadHost({ host_state: never, host_clients: never });
    var sheet = locked.elements['hw-unlock-overlay'];
    locked.listeners.host_state({ state: 'ready', identity: { locked: true, active: 'a1b2' } });
    assert.strictEqual(locked.reloads, 0);
    assert.strictEqual(sheet.removed, false, 'a locked identity keeps its PIN sheet');
    locked.listeners.host_state(READY);
    assert.strictEqual(sheet.removed, true, 'an identity unlocked elsewhere closes the PIN sheet');
    assert.strictEqual(locked.reloads, 1);

    // This window's unlock is out: its answer decides, so an erased
    // identity's notice outlives the host moving to the next identity.
    var pending = loadHost({ host_state: never, host_clients: never });
    var pendingSheet = pending.elements['hw-unlock-overlay'];
    pending.listeners.host_state({ state: 'ready', identity: { locked: true, active: 'a1b2' } });
    pending.context.hwUnlockPending = function() { return true; };
    pending.listeners.host_state({ state: 'ready', identity: { locked: false, active: 'c3d4' } });
    assert.strictEqual(pendingSheet.removed, false);
    assert.strictEqual(pending.reloads, 0);

    // A resync means the shell could not replay what this page missed.
    var gap = loadHost({ host_state: never, host_clients: never });
    assert.strictEqual(typeof gap.listeners.host_resync, 'function', 'the page must listen for host_resync');
    gap.listeners.host_state(READY);
    gap.listeners.host_resync(null);
    assert.strictEqual(gap.reloads, 1, 'a resync while ready re-reads every view at once');
    gap.listeners.host_resync(null);
    gap.listeners.host_state({ state: 'connecting' });
    gap.listeners.host_state(READY);
    assert.strictEqual(gap.reloads, 1, 'a page reloads at most once');

    var rerun = loadHost({ host_state: never, host_clients: never });
    rerun.listeners.host_state(READY);
    rerun.listeners.host_state({ state: 'connecting' });
    rerun.listeners.host_resync(null);
    assert.strictEqual(rerun.reloads, 0, 'a resync ahead of a new host run waits for it to be ready');
    rerun.listeners.host_state(READY);
    assert.strictEqual(rerun.reloads, 1, 'a new host run reloads once, not once per signal');

    var replayed = loadHost({ host_state: never, host_clients: never });
    replayed.listeners.host_state(READY);
    replayed.listeners.host_state({ state: 'connecting' });
    replayed.listeners.host_state(READY);
    replayed.listeners.host_resync(null);
    assert.strictEqual(replayed.reloads, 1, 'a resync right behind the reattach must not reload again');

    var firstAttach = loadHost({ host_state: never, host_clients: never });
    firstAttach.listeners.host_state({ state: 'connecting' });
    firstAttach.listeners.host_resync(null);
    assert.strictEqual(firstAttach.reloads, 0);
    firstAttach.listeners.host_state(READY);
    assert.strictEqual(firstAttach.reloads, 1, 'views loaded before a resync are stale even on the first connect');

    var pending = deferred();
    var early = loadHost({ host_state: pending.promise, host_clients: never });
    early.listeners.host_resync(null);
    pending.resolve(READY);
    await flush();
    assert.strictEqual(early.reloads, 1, 'a resync before the first state reloads once the host answers');

    var initial = deferred();
    var race = loadHost({ host_state: initial.promise, host_clients: never });
    race.listeners.host_state(READY);
    initial.resolve({ state: 'absent' });
    await flush();
    assert.strictEqual(race.context.hostState.state, 'ready', 'a live event outranks a slower first query');

    // The card has no Stop (Turn off is in Settings); one action runs at a time,
    // and the state is re-read after it.
    var controls = loadHost({ host_state: Promise.resolve(READY), host_clients: never });
    await flush();
    assert.strictEqual(await controls.context.runHostAction('stop'), false, 'the card cannot stop the network');
    assert(!controls.invokes.includes('host_stop'));
    var restarting = deferred();
    controls.responses.host_restart = restarting.promise;
    controls.responses.host_state = Promise.resolve({ state: 'absent' });
    var running = controls.context.runHostAction('restart');
    await flush();
    assert(controls.invokes.includes('host_restart'));
    assert.strictEqual(controls.elements['host-card-meta'].textContent, 'Restarting…');
    assert.strictEqual(controls.elements['host-restart-btn'].hidden, true);
    assert.strictEqual(await controls.context.runHostAction('start'), false, 'a second action waits for the first');
    restarting.resolve({ ok: true });
    assert.strictEqual(await running, true);
    assert.strictEqual(controls.context.hostState.state, 'absent', 'the service state is re-read after an action');
    assert.strictEqual(controls.elements['host-empty-action'].disabled, false);
    assert.strictEqual(controls.reloads, 0);

    controls.responses.host_start = Promise.resolve({ ok: true });
    controls.responses.host_state = Promise.resolve(READY);
    controls.click(controls.elements['host-empty-action']);
    await flush();
    await flush();
    assert(controls.invokes.includes('host_start'));
    assert.strictEqual(controls.confirms.length, 0, 'starting needs no confirmation');
    assert.strictEqual(controls.reloads, 1, 'a started service reattaches every view');

    // Turn on stays on its way until the host attaches: a phone's tunnel serves a moment after the
    // Start answers, and a gate offering Turn on again meanwhile reads as a tap that did nothing.
    var OFF = { state: 'absent', blocked: 'stopped' };
    var waiting = loadHost({ host_state: Promise.resolve(OFF), host_clients: never });
    await flush();
    assert.strictEqual(waiting.elements['host-empty-action'].textContent, 'Turn on');
    waiting.responses.host_start = Promise.resolve({ ok: true });
    waiting.responses.host_state = Promise.resolve({ state: 'absent' });
    assert.strictEqual(await waiting.context.runHostAction('start'), true);
    assert.strictEqual(waiting.elements['host-empty-action'].textContent, 'Turning on…',
        'a start the service took is shown as on its way');
    assert.strictEqual(waiting.elements['host-empty-action'].disabled, true, 'a second Turn on cannot start it again');
    waiting.listeners.host_state({ state: 'connecting' });
    assert.strictEqual(waiting.elements['host-empty-action'].textContent, 'Turning on…');
    waiting.listeners.host_state(READY);
    assert.strictEqual(waiting.reloads, 1, 'the host attaching ends the wait with the reload');
    assert.strictEqual(waiting.context._hostPendingAction, null);

    var refused = loadHost({ host_state: Promise.resolve(OFF), host_clients: never });
    await flush();
    refused.responses.host_start = Promise.resolve({ ok: true });
    refused.responses.host_state = Promise.resolve({ state: 'absent' });
    await refused.context.runHostAction('start');
    refused.listeners.host_state(OFF);
    assert.strictEqual(refused.elements['host-empty-action'].textContent, 'Turn on', 'a service that stays off offers Turn on again');
    assert.strictEqual(refused.elements['host-empty-action'].disabled, false);
    assert(refused.timers.every(function(timer) { return timer.cleared; }), 'the wait is dropped with it');

    var slow = loadHost({ host_state: Promise.resolve(OFF), host_clients: never });
    await flush();
    slow.responses.host_start = Promise.resolve({ ok: true });
    slow.responses.host_state = Promise.resolve({ state: 'absent' });
    await slow.context.runHostAction('start');
    var wait = slow.timers.filter(function(timer) { return !timer.cleared; });
    assert.strictEqual(wait.length, 1);
    assert.strictEqual(wait[0].ms, 20000);
    wait[0].fn();
    assert.strictEqual(slow.elements['host-empty-action'].textContent, 'Turn on', 'the wait is bounded');
    assert.strictEqual(slow.reloads, 0);

    // A long move: the service says so, and Turn on stays disabled past the start's wait.
    var long = loadHost({ host_state: Promise.resolve(OFF), host_clients: never });
    await flush();
    long.responses.host_start = Promise.resolve({ ok: true });
    long.responses.host_state = Promise.resolve({ state: 'absent' });
    await long.context.runHostAction('start');
    long.listeners.host_state({ state: 'absent', blocked: 'moving' });
    long.timers.filter(function(timer) { return !timer.cleared; }).forEach(function(timer) { timer.fn(); });
    assert.strictEqual(long.elements['host-empty-action'].textContent, 'Moving…');
    assert.strictEqual(long.elements['host-empty-action'].disabled, true, 'Turn on waits for the move');
    long.listeners.host_state(READY);
    assert.strictEqual(long.reloads, 1);

    var served = loadHost({ host_state: Promise.resolve(OFF), host_clients: never });
    await flush();
    served.responses.host_start = Promise.resolve({ ok: true });
    served.responses.host_state = Promise.resolve(READY);
    await served.context.runHostAction('start');
    assert.strictEqual(served.context._hostPendingAction, null, 'a host already serving needs no wait');
    assert(served.timers.every(function(timer) { return timer.cleared; }));

    var restart = loadHost({ host_state: Promise.resolve(READY), host_clients: never });
    await flush();
    restart.responses.host_restart = Promise.resolve({ ok: true });
    assert.strictEqual(await restart.context.runHostAction('restart'), true);
    assert.strictEqual(restart.reloads, 1, 'a restarted service is a new session');
    assert.strictEqual(restart.confirms.length, 0);
    assert.strictEqual(await restart.context.runHostAction('delete'), false);
    assert(!restart.invokes.includes('host_delete'), 'only start and restart are callable');

    var failing = loadHost({ host_state: Promise.resolve(READY), host_clients: never });
    await flush();
    failing.responses.host_restart = failure('internal', 'pipe closed');
    assert.strictEqual(await failing.context.runHostAction('restart'), false);
    assert.deepStrictEqual(failing.toasts[failing.toasts.length - 1], ['Couldn’t restart the network', 'toast-error'],
        'internal failures keep the actionable fallback');
    failing.responses.host_restart = failure('conflict', 'A call is still active');
    assert.strictEqual(await failing.context.runHostAction('restart'), false);
    assert.deepStrictEqual(failing.toasts[failing.toasts.length - 1], ['A call is still active', 'toast-error'],
        'reviewed host refusals reach the user');
    assert.strictEqual(failing.context._hostPendingAction, null);
    assert.strictEqual(failing.elements['host-card-meta'].textContent, 'Running · v1.0.31');
    assert.strictEqual(failing.elements['host-restart-btn'].hidden, false);
    failing.elements['host-empty-action'].disabled = true;
    failing.click(failing.elements['host-empty-action']);
    await flush();
    assert(!failing.invokes.includes('host_start'), 'a disabled control must not act');
    assert.strictEqual(failing.reloads, 0);

    var lockedHost = loadHost({
        host_state: Promise.resolve({ state: 'ready', identity: { locked: true, active: 'a1b2' } }),
        host_clients: never,
        api_startup_progress: Promise.resolve({ stage: 'hw_locked', hw_locked: 'a1b2', hw_locked_kind: 'yubikey' })
    });
    await flush();
    assert.strictEqual(lockedHost.elements['host-unlock-btn'].hidden, false);
    assert.strictEqual(lockedHost.elements['host-card'].dataset.tone, 'warning');
    lockedHost.elements['host-unlock-btn'].listeners.click();
    await flush();
    assert.deepStrictEqual(lockedHost.unlocks, [['a1b2', 'yubikey']], 'Unlock opens the shared PIN prompt');

    assert(/\.host-gate\s*\{\s*display:\s*none;\s*\}/.test(viewsCss));
    assert(/body\[data-host-state="absent"\] \.main-content > \.view,\s*body\[data-host-state="version_mismatch"\] \.main-content > \.view\s*\{\s*display:\s*none;/.test(viewsCss),
        'every host-backed view must yield while the service is down');
    assert(/body\[data-host-state="absent"\] \.host-gate,\s*body\[data-host-state="version_mismatch"\] \.host-gate\s*\{[^}]*display:\s*flex;[^}]*visibility:\s*visible;/.test(viewsCss),
        'the gate must show through the setup gate, which hides .main-content');
    assert(/id="host-empty-action" data-host-action="start"/.test(html));
    assert(!/host-stop-btn|data-host-action="stop"/.test(html), 'the card has no Stop');
    assert(/<span class="ui-dot host-card-dot" id="host-card-dot"/.test(html), 'the card\'s dot takes its tone from the card');
    assert(html.indexOf('/static/js/host.js') < html.indexOf('/static/js/tauri_events.js'));
    assert(shellSource.includes('pub const HOST_STATE_EVENT: &str = "host_state";') &&
        shellSource.includes('pub const HOST_RESYNC_EVENT: &str = "host_resync";'),
        'the page listens under the names the shell emits');
    assert(/LinkEvent::Resync => \{\s*let _ = handle\.emit\(HOST_RESYNC_EVENT, \(\)\);/.test(shellSource),
        'the shell relays every link resync to the page');

    console.log('Host card tests passed');
}

main().catch(function(error) {
    console.error(error);
    process.exitCode = 1;
});
