// Network service lifecycle: the service card in Settings and its controls, the
// attached-app list, and the gate every host-backed view shows while it is down.

var HOST_STATES = ['absent', 'connecting', 'starting', 'ready', 'version_mismatch', 'switching'];
var HOST_CLIENT_KINDS = ['messenger', 'network_app', 'browser', 'cli', 'third_party'];
var HOST_CLIENT_NAMES = {
    messenger: 'Ratspeak',
    network_app: 'Ratspeak Core',
    browser: 'Ratspeak Browser',
    cli: 'Command line',
    third_party: 'Third-party app'
};
var HOST_ACTION_PROGRESS = { start: 'Turning on…', restart: 'Restarting…' };
var HOST_ACTION_FAILURES = {
    start: 'Couldn’t turn on Ratspeak Core',
    restart: 'Couldn’t restart the network'
};

var HOST_UPDATES = ['app', 'network', 'both'];
var HOST_BLOCKS = ['profile_in_use', 'newer_database', 'stopped', 'not_added', 'superseded', 'storage', 'incomplete', 'update_messenger',
    'adopting', 'adopt_failed', 'legacy_profile', 'handover', 'moving'];
var HOST_ADOPT_STAGES = ['copy', 'update', 'check'];
// The one-time update shows its steps only once it has taken this long.
var HOST_ADOPTING_SHOWN_AFTER_MS = 1000;

var hostState = { state: 'connecting', identity: null, host_version: '', update: '' };
var _hostAppVersion = '';
var hostClients = [];
var _hostStateObserved = false;
var _hostWasReady = false;
var _hostUnavailableSeen = false;
var _hostReloading = false;
var _hostWasLocked = false;
var _hostPendingAction = null;
var _hostReturnReloads = false;

function normalizeHostState(payload) {
    payload = payload && typeof payload === 'object' ? payload : {};
    var identity = payload.identity && typeof payload.identity === 'object' ? payload.identity : null;
    // Ratspeak's offline host keeps its messages while Ratspeak Core is off: here that is off, with Turn on.
    var offline = payload.state === 'ready' && payload.offline === true;
    return {
        state: offline ? 'absent' : HOST_STATES.indexOf(payload.state) !== -1 ? payload.state : 'connecting',
        host_version: typeof payload.host_version === 'string' ? payload.host_version : '',
        // On a mismatch, which side an update fixes: this app or the service.
        update: HOST_UPDATES.indexOf(payload.update) !== -1 ? payload.update : '',
        // Why no service can run: another copy owns the data, or it is newer.
        blocked: offline ? 'stopped' : HOST_BLOCKS.indexOf(payload.blocked) !== -1 ? payload.blocked : '',
        // The one-time update of Ratspeak 1.x data: its stage, and the database's size.
        adopting: payload.adopting && typeof payload.adopting === 'object' ? {
            stage: HOST_ADOPT_STAGES.indexOf(payload.adopting.stage) !== -1 ? payload.adopting.stage : 'copy',
            bytes: typeof payload.adopting.bytes === 'number' ? payload.adopting.bytes : 0
        } : null,
        // Why the last start could not open the data.
        failure: payload.failure && typeof payload.failure === 'object' ? {
            reason: typeof payload.failure.reason === 'string' ? payload.failure.reason : '',
            short_by: typeof payload.failure.short_by === 'number' ? payload.failure.short_by : 0,
            detail: typeof payload.failure.detail === 'string' ? payload.failure.detail : ''
        } : null,
        can_quit_old: payload.can_quit_old === true,
        identity: identity ? {
            locked: identity.locked === true,
            active: typeof identity.active === 'string' ? identity.active : ''
        } : null
    };
}

// `appVersion` is this app's own; a host still running an older build says so.
function hostStatusModel(state, pendingAction, appVersion) {
    var locked = state.state === 'ready' && !!(state.identity && state.identity.locked);
    var version = state.host_version ? 'v' + state.host_version : '';
    var stale = !!(appVersion && state.host_version && appVersion !== state.host_version);
    if (pendingAction) {
        return { tone: 'progress', meta: HOST_ACTION_PROGRESS[pendingAction], actions: [], locked: locked };
    }
    if (state.state === 'ready') {
        return {
            tone: locked ? 'warning' : 'online',
            meta: ['Running', version, locked ? 'Identity locked' : '', stale ? 'Restart to update' : ''].filter(Boolean).join(' · '),
            actions: locked ? ['unlock', 'restart'] : ['restart'],
            locked: locked
        };
    }
    if (state.state === 'version_mismatch') {
        // An older service restarts into the one installed with this app; a
        // newer one would only be replaced by an older copy.
        return state.update === 'network'
            ? { tone: 'warning', meta: ['Needs a restart', version].filter(Boolean).join(' · '), actions: ['restart'], locked: false }
            : { tone: 'warning', meta: 'Needs an update', actions: [], locked: false };
    }
    if (state.blocked === 'profile_in_use') {
        return { tone: 'warning', meta: 'Ratspeak 1.1 is still open', actions: [], locked: false };
    }
    if (state.blocked === 'adopting') {
        return { tone: 'progress', meta: 'Updating your data…', actions: [], locked: false };
    }
    if (state.blocked === 'moving') {
        return { tone: 'progress', meta: 'Moving your data…', actions: [], locked: false };
    }
    if (state.blocked === 'handover') {
        return { tone: 'warning', meta: 'Your data is still in Ratspeak', actions: ['start'], locked: false };
    }
    if (state.blocked === 'adopt_failed') {
        return { tone: 'warning', meta: 'Your data wasn’t changed', actions: ['start'], locked: false };
    }
    if (state.blocked === 'newer_database') {
        return { tone: 'warning', meta: 'Needs an update', actions: [], locked: false };
    }
    if (state.blocked === 'stopped' || state.blocked === 'not_added') {
        return { tone: 'offline', meta: 'Off', actions: ['start'], locked: false };
    }
    if (state.blocked === 'superseded') {
        return { tone: 'offline', meta: 'Another VPN is on', actions: ['start'], locked: false };
    }
    if (state.blocked === 'update_messenger') {
        return { tone: 'warning', meta: 'Update Ratspeak first', actions: ['start'], locked: false };
    }
    if (state.blocked === 'storage' || state.blocked === 'incomplete') {
        return { tone: 'warning', meta: 'Could not start', actions: ['start'], locked: false };
    }
    if (state.state === 'absent') return { tone: 'offline', meta: 'Off', actions: [], locked: false };
    if (state.state === 'switching') return { tone: 'progress', meta: 'Switching identity…', actions: [], locked: false };
    if (state.state === 'starting') return { tone: 'progress', meta: 'Starting…', actions: [], locked: false };
    return { tone: 'progress', meta: 'Connecting…', actions: [], locked: false };
}

function hostEmptyStateModel(state) {
    if (state.state === 'version_mismatch' && state.update === 'network') {
        return {
            title: 'The network needs a restart',
            description: 'It is older than this app. Restart it to continue.',
            action: 'restart',
            label: 'Restart'
        };
    }
    if (state.state === 'version_mismatch') {
        return {
            title: 'Update Ratspeak Core',
            description: 'The network is newer than this app. Get the latest Ratspeak Core to continue.',
            action: 'update',
            label: 'Get the update'
        };
    }
    // Ratspeak 1.1 holds the data; the host starts by itself once it quits. With
    // its window closed 1.1 keeps running from its menu bar or tray icon.
    if (state.blocked === 'profile_in_use') {
        return {
            title: 'Ratspeak 1.1 is still open',
            description: state.can_quit_old
                ? 'Quit it to continue. It may still be running in the menu bar.'
                : 'Quit it to continue. It may still be running in the tray: choose Quit Ratspeak from its icon.',
            action: state.can_quit_old ? 'quit_old' : '',
            label: state.can_quit_old ? 'Quit Ratspeak 1.1' : '',
            busy: true
        };
    }
    if (state.blocked === 'adopting') {
        return {
            title: 'Updating your data',
            description: 'This happens once and takes a moment.',
            action: '',
            label: '',
            steps: hostAdoptionSteps(state.adopting)
        };
    }
    if (state.blocked === 'adopt_failed') {
        var short = state.failure && state.failure.reason === 'no_space' && state.failure.short_by;
        return {
            title: 'Your data wasn’t changed',
            description: short
                ? 'Free up ' + hostSize(short) + ', then try again.'
                // Android: the data is Ratspeak's, waiting to move here.
                : typeof isAndroid === 'function' && isAndroid()
                    ? 'Ratspeak Core couldn’t finish moving it, so everything is as it was and stays in Ratspeak.'
                    : 'Ratspeak couldn’t finish updating it, so everything is as it was, and Ratspeak 1.1 can still open it.',
            action: 'start',
            label: 'Try again',
            secondary: state.failure && state.failure.detail ? 'copy_details' : '',
            secondaryLabel: 'Copy details'
        };
    }
    if (state.blocked === 'newer_database') {
        return {
            title: 'Update Ratspeak Core',
            description: 'Your data was saved by a newer Ratspeak Core. Get the latest Ratspeak Core to open it.',
            action: 'update',
            label: 'Get the update'
        };
    }
    if (state.blocked === 'storage') {
        return {
            title: 'Ratspeak Core could not start',
            description: 'It could not open your data. Make sure the phone has free space, then try again.',
            action: 'start',
            label: 'Try again',
            secondary: state.failure && state.failure.detail ? 'copy_details' : '',
            secondaryLabel: 'Copy details'
        };
    }
    // Android: Ratspeak keeps its copy until Ratspeak Core has the profile.
    if (state.blocked === 'handover') {
        return {
            title: 'Your data is still in Ratspeak',
            description: 'Ratspeak Core couldn’t move it here, so nothing changed. Try again in a moment.',
            action: 'start',
            label: 'Try again',
            secondary: state.failure && state.failure.detail ? 'copy_details' : '',
            secondaryLabel: 'Copy details'
        };
    }
    // Android: the move runs in the service and can take minutes; Turn on waits for it.
    if (state.blocked === 'moving') {
        return {
            title: 'Moving your data',
            description: 'Ratspeak Core is moving your identities and messages from Ratspeak. This happens once.',
            action: 'start',
            label: 'Moving…',
            disabled: true,
            busy: true
        };
    }
    if (state.blocked === 'incomplete') {
        return {
            title: 'Ratspeak Core is incomplete',
            description: 'Part of the app is missing. Reinstall Ratspeak Core to continue.',
            action: '',
            label: ''
        };
    }
    // Android: Ratspeak from before Ratspeak Core holds the user's data and
    // cannot hand it over, so no network starts on an empty profile.
    if (state.blocked === 'update_messenger') {
        return {
            title: 'Update Ratspeak first',
            description: 'Ratspeak Core takes over your identities and messages from Ratspeak. ' +
                'Update Ratspeak, then try again.',
            action: 'start',
            label: 'Try again'
        };
    }
    // iOS without its VPN (declined, or removed in Settings): Turn on asks again. iOS highlights
    // Don't Allow, so the copy names the button to choose.
    if (state.blocked === 'not_added') {
        return {
            title: 'Ratspeak Core is off',
            description: 'iOS needs to add Ratspeak Core’s VPN before it can connect. ' +
                'Tap Turn on, then choose Allow. Your browsing never goes through it.',
            action: 'start',
            label: 'Turn on'
        };
    }
    // iOS: another VPN took the one slot; said before Turn on, which takes it back.
    if (state.blocked === 'superseded') {
        return {
            title: 'Another VPN is on',
            description: 'Turning on Ratspeak Core turns it off.',
            action: 'start',
            label: 'Turn on'
        };
    }
    // One vocabulary with the tray, the nav, and the foot: off and on.
    return {
        title: 'Ratspeak Core is off',
        description: 'Turn it on to manage connections, identities, and hosting. ' +
            'Ratspeak can’t send or receive messages until then.',
        action: 'start',
        label: 'Turn on'
    };
}

// A size as the update's steps show it: whole megabytes, at least 1 MB.
function hostSize(bytes) {
    var mb = Math.max(1, Math.ceil(bytes / (1024 * 1024)));
    return mb >= 1024 ? (Math.round(mb / 102.4) / 10) + ' GB' : mb + ' MB';
}

// The one-time update's three steps, done up to the current one.
function hostAdoptionSteps(adopting) {
    var at = HOST_ADOPT_STAGES.indexOf(adopting ? adopting.stage : 'copy');
    if (at < 0) at = 0;
    var labels = ['Save a copy of your 1.1 data', 'Update messages and contacts', 'Check everything'];
    return labels.map(function(label, index) {
        return {
            label: label,
            state: index < at ? 'done' : index === at ? 'running' : 'pending',
            meta: index === 0 && adopting && adopting.bytes && index < at ? hostSize(adopting.bytes) : ''
        };
    });
}

// The host's name for an app, else its kind's.
function hostClientName(client) {
    var name = client && typeof client.name === 'string' ? client.name.trim() : '';
    return name || HOST_CLIENT_NAMES[client && client.kind] || '';
}

// The apps Turn off takes offline, each once: only those attached now (one
// that isn't running loses nothing), never this app or the command line. The
// tray's native dialog follows the same rule (tray.rs).
function hostOfflineAppNames(clients) {
    var names = [];
    (Array.isArray(clients) ? clients : []).filter(function(client) {
        return client && HOST_CLIENT_KINDS.indexOf(client.kind) !== -1 && client.attached !== false &&
            client.kind !== 'network_app' && client.kind !== 'cli';
    }).sort(function(a, b) {
        return HOST_CLIENT_KINDS.indexOf(a.kind) - HOST_CLIENT_KINDS.indexOf(b.kind);
    }).forEach(function(client) {
        var name = hostClientName(client);
        if (name && names.indexOf(name) === -1) names.push(name);
    });
    return names;
}

function hostTurnOffMessage(names) {
    var wait = 'Messages wait until you turn it on again.';
    if (!names.length) return wait;
    var last = names[names.length - 1];
    var list = names.length === 1 ? last
        : names.length === 2 ? names[0] + ' and ' + last
        : names.slice(0, -1).join(', ') + ', and ' + last;
    return list + (names.length === 1 ? ' goes' : ' go') + ' offline. ' + wait;
}

// One row per connected app and version: an app may hold several connections
// (on Android the messenger's alerts client runs beside its window). The list
// also holds apps seen before (`attached` false), which only Turn off names.
function hostClientRows(clients, nowSeconds) {
    var apps = [];
    (Array.isArray(clients) ? clients : []).forEach(function(client) {
        if (!client || typeof client.id !== 'string' || HOST_CLIENT_KINDS.indexOf(client.kind) === -1) return;
        if (client.attached === false) return;
        var version = client.app_version || '';
        var connectedAt = Number(client.connected_at) || 0;
        var app = apps.find(function(row) { return row.kind === client.kind && row.app_version === version; });
        if (!app) {
            apps.push({ id: client.id, kind: client.kind, name: hostClientName(client), app_version: version,
                visible: client.visible === true, connected_at: connectedAt });
            return;
        }
        app.visible = app.visible || client.visible === true;
        if (connectedAt && (!app.connected_at || connectedAt < app.connected_at)) {
            app.id = client.id;
            app.connected_at = connectedAt;
        }
    });
    return apps.sort(function(a, b) {
        var kind = HOST_CLIENT_KINDS.indexOf(a.kind) - HOST_CLIENT_KINDS.indexOf(b.kind);
        return kind || a.connected_at - b.connected_at;
    }).map(function(app) {
        var since = RS.relativeTimeFrom(nowSeconds, app.connected_at);
        return {
            id: app.id,
            kind: app.kind,
            name: app.name,
            current: app.kind === 'network_app',
            visible: app.visible,
            meta: [
                app.app_version ? 'v' + app.app_version : '',
                app.visible ? 'Open' : 'Window closed',
                since ? 'Connected ' + since : ''
            ].filter(Boolean).join(' · ')
        };
    });
}

function renderHostCard() {
    var card = document.getElementById('host-card');
    if (!card) return;
    var model = hostStatusModel(hostState, _hostPendingAction, _hostAppVersion);
    card.dataset.state = hostState.state;
    card.dataset.tone = model.tone;
    var meta = document.getElementById('host-card-meta');
    if (meta) meta.textContent = model.meta;
    [['unlock', 'host-unlock-btn'], ['restart', 'host-restart-btn']].forEach(function(entry) {
        var button = document.getElementById(entry[1]);
        if (button) button.hidden = model.actions.indexOf(entry[0]) === -1;
    });
}

function renderHostClients() {
    var section = document.getElementById('host-clients');
    var list = document.getElementById('host-clients-list');
    if (!section || !list) return;
    var rows = hostState.state === 'ready' ? hostClientRows(hostClients, Date.now() / 1000) : [];
    section.hidden = rows.length === 0;
    list.innerHTML = rows.map(function(row) {
        return '<div class="ui-prop host-client" role="listitem" data-kind="' + row.kind + '" data-visible="' + row.visible + '">' +
            '<span class="ui-dot' + (row.visible ? ' ui-dot--online' : '') + '" aria-hidden="true"></span>' +
            '<span class="ui-prop-text">' +
                '<span class="ui-prop-label host-client-name">' + escapeHtml(row.name) + '</span>' +
                '<span class="ui-prop-desc host-client-meta">' + escapeHtml(row.meta) + '</span>' +
            '</span>' +
            (row.current ? '<span class="ui-tag">This app</span>' : '') +
        '</div>';
    }).join('');
}

var _hostAdoptingSince = 0;

function renderHostEmptyState() {
    var model = hostEmptyStateModel(hostState);
    // A quick update stays "Starting…": its steps show only past a second.
    if (hostState.blocked === 'adopting') {
        var now = Date.now();
        if (!_hostAdoptingSince) {
            _hostAdoptingSince = now;
            setTimeout(renderHostEmptyState, HOST_ADOPTING_SHOWN_AFTER_MS);
        }
        if (now - _hostAdoptingSince < HOST_ADOPTING_SHOWN_AFTER_MS) {
            model = { title: 'Ratspeak Core is starting', description: '', action: '', label: '' };
        }
    } else {
        _hostAdoptingSince = 0;
    }
    var steps = document.getElementById('host-empty-steps');
    if (steps) {
        steps.hidden = !model.steps;
        steps.innerHTML = (model.steps || []).map(function(step) {
            // The running step is the stylesheet's active one.
            return '<li class="progress-step' + (step.state === 'running' ? ' is-active' : step.state !== 'pending' ? ' is-' + step.state : '') + '">' +
                '<span class="progress-step-dot" aria-hidden="true"></span>' +
                '<span class="progress-step-label">' + escapeHtml(step.label) + '</span>' +
                '<span class="progress-step-meta">' + escapeHtml(step.meta) + '</span></li>';
        }).join('');
    }
    var spinner = document.getElementById('host-empty-spinner');
    if (spinner) spinner.hidden = !model.busy;
    var secondary = document.getElementById('host-empty-secondary');
    if (secondary) {
        secondary.hidden = !model.secondary;
        secondary.dataset.hostAction = model.secondary || '';
        secondary.textContent = model.secondaryLabel || '';
    }
    var title = document.getElementById('host-empty-title');
    var description = document.getElementById('host-empty-desc');
    var button = document.getElementById('host-empty-action');
    if (title) title.textContent = model.title;
    if (description) description.textContent = model.description;
    if (button) {
        button.dataset.hostAction = model.action;
        button.hidden = !model.action;
        button.disabled = !!_hostPendingAction || !!model.disabled;
        button.textContent = _hostPendingAction ? HOST_ACTION_PROGRESS[_hostPendingAction] : model.label;
    }
}

// Settings stays reachable while the network is stopped: rows this app
// answers itself keep working, and everything else waits for the network.
function syncSettingsHostAvailability() {
    var view = document.getElementById('view-settings');
    if (!view) return;
    var stopped = hostState.state === 'absent';
    function walk(node) {
        Array.prototype.forEach.call(node.children, function(child) {
            var shell = child.hasAttribute('data-shell-setting');
            var holdsShell = !shell && !!child.querySelector('[data-shell-setting]');
            var inert = stopped && !shell && !holdsShell;
            child.inert = inert;
            child.classList.toggle('settings-host-inert', inert);
            if (holdsShell) walk(child);
        });
    }
    Array.prototype.forEach.call(view.querySelectorAll('.settings-panel'), walk);
    if (typeof syncSettingsStoppedNote === 'function') syncSettingsStoppedNote();
}

// The banner names the rows that still work only on the panel that has them.
function syncSettingsStoppedNote() {
    var note = document.getElementById('settings-stopped-shell-note');
    if (!note) return;
    var panel = document.querySelector('#view-settings .settings-panel.settings-panel-selected');
    var live = panel ? Array.prototype.some.call(panel.querySelectorAll('[data-shell-setting]'), function(row) {
        return !row.hidden && !(row.parentElement && row.parentElement.closest('[hidden]'));
    }) : false;
    note.hidden = !live;
}

function renderHost() {
    document.body.dataset.hostState = hostState.state;
    renderHostCard();
    renderHostClients();
    renderHostEmptyState();
    syncSettingsHostAvailability();
    if (typeof renderShellReach === 'function') renderShellReach();
    if (typeof syncTurnOffAction === 'function') syncTurnOffAction();
}

// Onboarding holds the page and ends with its own reload (setup.js); a restart it asked for still reloads.
function hostReloadHeld() {
    return !_hostReturnReloads && typeof setupOwnsPage === 'function' && setupOwnsPage();
}

// The page starts over on the host's return even during onboarding.
function hostReloadOnReturn() {
    _hostReturnReloads = true;
}

// Every view bootstraps its data from the host at load; reattach the same way, once.
function reloadFromHost() {
    _hostUnavailableSeen = false;
    if (_hostReloading) return;
    _hostReloading = true;
    window.location.reload();
}

function applyHostState(payload) {
    hostState = normalizeHostState(payload);
    _hostStateObserved = true;
    if (_hostStartWait && hostStartSettled(hostState)) endHostStartWait();
    renderHost();
    var state = hostState.state;
    var locked = !!(hostState.identity && hostState.identity.locked);
    // The first connect of a page load is not a loss; a reconnect after ready
    // is. Views read while the runtime was starting are re-read too.
    if (state === 'absent' || state === 'version_mismatch' || state === 'starting' ||
            (state === 'connecting' && _hostWasReady)) {
        _hostUnavailableSeen = true;
    } else if (state === 'ready') {
        // Unlocked here or in another app: the PIN sheet goes, and the views
        // re-read the unlocked identity.
        var unlockedElsewhere = _hostWasLocked && !locked &&
            !(typeof hwUnlockPending === 'function' && hwUnlockPending());
        _hostWasLocked = locked;
        if (unlockedElsewhere) {
            var sheet = document.getElementById('hw-unlock-overlay');
            if (sheet) sheet.remove();
        }
        if (unlockedElsewhere || (_hostUnavailableSeen && !hostReloadHeld())) {
            reloadFromHost();
            return;
        }
        _hostUnavailableSeen = false;
        _hostWasReady = true;
        if (typeof refreshShellReach === 'function') refreshShellReach();
        // Attached again, as on a phone's return: Bluetooth Peer waiting for its permission asks here.
        if (typeof _askBlePermissionOnArrival === 'function') _askBlePermissionOnArrival();
    }
}

// The shell could not replay what this page missed (a new host run or identity,
// or a gap): re-read every view now, or once the host is ready again.
function applyHostResync() {
    if (hostReloadHeld()) return;
    if (hostState.state === 'ready') reloadFromHost();
    else _hostUnavailableSeen = true;
}

function applyHostClients(payload) {
    hostClients = Array.isArray(payload) ? payload : [];
    renderHostClients();
}

// A Start answers once the service is asked, but a phone's tunnel or service takes a moment to serve:
// Turn on stays "Turning on…" until the host attaches, the service names a block again, or this passes.
var HOST_START_WAIT_MS = 20000;
var _hostStartWait = null;

function endHostStartWait() {
    if (_hostStartWait) clearTimeout(_hostStartWait);
    _hostStartWait = null;
    if (_hostPendingAction !== 'start') return;
    _hostPendingAction = null;
    renderHost();
}

// While a Start waits: anything but no host (or one being reached) ends it.
function hostStartSettled(state) {
    return (state.state !== 'absent' && state.state !== 'connecting') || !!state.blocked;
}

function runHostAction(action) {
    if (_hostPendingAction || !HOST_ACTION_PROGRESS[action]) return Promise.resolve(false);
    _hostPendingAction = action;
    renderHost();
    return RS.invoke('host_' + action).then(function() {
        // A started or restarted host is a new session; its data is re-read on ready.
        _hostUnavailableSeen = true;
        if (action === 'start') _hostStartWait = setTimeout(endHostStartWait, HOST_START_WAIT_MS);
        return RS.invoke('host_state').then(applyHostState, function() {}).then(function() { return true; });
    }, function(error) {
        showToast(toastErrorCopy(error, HOST_ACTION_FAILURES[action]), 'toast-error', 5000);
        return false;
    }).then(function(ok) {
        if (ok && action === 'start' && _hostStartWait && !hostStartSettled(hostState)) return ok;
        if (_hostStartWait) clearTimeout(_hostStartWait);
        _hostStartWait = null;
        _hostPendingAction = null;
        renderHost();
        return ok;
    });
}

function unlockHostIdentity() {
    return RS.invoke('api_startup_progress').then(function(progress) {
        if (progress && progress.stage === 'hw_locked') showHwUnlock(progress.hw_locked, progress.hw_locked_kind);
    }).catch(function(error) {
        showToast(toastErrorCopy(error, 'Could not open the unlock prompt'), 'toast-error', 4000);
    });
}

document.addEventListener('click', function(event) {
    var trigger = event.target.closest && event.target.closest('[data-host-action]');
    if (!trigger || trigger.disabled) return;
    if (trigger.dataset.hostAction === 'update') {
        Promise.resolve(RS.openExternalUrl(RATSPEAK_DOWNLOAD_URL)).catch(function() {});
        return;
    }
    if (trigger.dataset.hostAction === 'quit_old') {
        RS.invoke('quit_old_app').catch(function() {});
        return;
    }
    if (trigger.dataset.hostAction === 'copy_details') {
        var detail = hostState.failure ? hostState.failure.detail : '';
        Promise.resolve(navigator.clipboard && navigator.clipboard.writeText(detail)).then(function() {
            showToast('Copied', 'toast-success', 2000);
        }, function() {});
        return;
    }
    runHostAction(trigger.dataset.hostAction);
});

var _hostUnlockButton = document.getElementById('host-unlock-btn');
if (_hostUnlockButton) _hostUnlockButton.addEventListener('click', unlockHostIdentity);

renderHost();

RS.listen('host_state', applyHostState);
RS.listen('host_resync', applyHostResync);
RS.listen('host_clients', applyHostClients);

RS.invoke('host_state').then(function(payload) {
    if (!_hostStateObserved) applyHostState(payload);
}).catch(function() {
    if (!_hostStateObserved) applyHostState({ state: 'absent' });
});

RS.invoke('host_clients').then(applyHostClients).catch(function() {});

RS.invoke('app_info').then(function(info) {
    _hostAppVersion = info && typeof info.version === 'string' ? info.version : '';
    renderHostCard();
}).catch(function() {});
