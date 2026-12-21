// Benshi radios (Radtel RT-660, VGC VR-N76, BTech UV-PRO): VHF/UHF radios with a
// KISS TNC over Bluetooth LE. Pick one nearby, give it a nickname and your
// callsign, make it the default, and see how its link is doing.
//
// RS.benshi.openChooser()   Add a radio: LoRa (RNode) or Benshi.
// RS.benshi.openPicker()    Scan, pick, nickname, callsign, default, radio control.
// RS.benshi.openEdit(name)  The same form for a saved radio's interface.
// RS.benshi.remove(name)    Remove its interface, and optionally forget it.
// RS.benshi.stateFor(name)  The link state the host last reported for it.
(function() {
    'use strict';
    var B = RS.benshi = { states: {} };
    var POLL_MS = 3000;
    var CALLSIGN = /^[A-Za-z0-9]{1,6}$/;
    var pollTimer = null;
    var statesSig = '';
    var picker = null;

    function K() { return RS.kit; }
    function icon(name, cls) { return K() ? K().icon(name, cls) : ''; }
    function esc(v) { return escapeHtml(v == null ? '' : String(v)); }
    function toast(msg, tone) { if (typeof showToast === 'function') showToast(msg, tone || 'toast-success', 3000); }
    function fail(err, fallback) { if (typeof showToast === 'function') showToast((err && err.message) || fallback, 'toast-error', 6000); }

    // ------------------------------------------------------------------ link states
    // What a person reads for each state, short (row) and as a sentence (detail).
    var WORDS = {
        searching: 'Looking for the radio…',
        connecting: 'Connecting…',
        online: 'Connected',
        transmit_stuck: 'Not transmitting',
        offline: 'Can’t reach the radio',
        stopped: 'Stopped'
    };
    B.words = function(st) { return st ? WORDS[st.state] || '' : ''; };
    B.stateFor = function(name) { return B.states[name] || null; };
    // A state that needs the person: the row says it, the detail explains it.
    B.trouble = function(st) { return !!st && (st.state === 'transmit_stuck' || st.state === 'offline'); };

    function configured() {
        var ifaces = window._cachedConfigIfaces;
        return ifaces && Array.isArray(ifaces.benshi) ? ifaces.benshi : [];
    }
    function savedIface(name) {
        return configured().filter(function(i) { return i.name === name; })[0] || null;
    }
    B.configured = configured;

    function poll() {
        if (!configured().length || document.visibilityState !== 'visible') return;
        RS.invoke('api_benshi_radio_states').then(function(reply) {
            var next = {};
            ((reply && reply.radios) || []).forEach(function(r) { next[r.name] = r; });
            var sig = JSON.stringify(next);
            B.states = next;
            if (sig === statesSig) return;
            statesSig = sig;
            if (RS.networkView && typeof RS.networkView.render === 'function') RS.networkView.render(true);
        }).catch(function() {});
    }
    B.poll = poll;
    function startPolling() {
        if (pollTimer) return;
        pollTimer = setInterval(poll, POLL_MS);
        document.addEventListener('visibilitychange', function() { if (document.visibilityState === 'visible') poll(); });
    }

    // ------------------------------------------------------------------ add a radio: which kind
    B.openChooser = function() {
        if (!K() || typeof K().dialog !== 'function') { if (typeof openRnodeModal === 'function') openRnodeModal('ble'); return; }
        var built = K().dialog({
            title: 'Add a radio',
            size: 'sm',
            body: '<div class="ui-group">' +
                '<button type="button" class="ui-prop" data-radio-kind="rnode">' + icon('tower', 'lead') +
                    '<span class="ui-prop-text"><span class="ui-prop-label">LoRa radio (RNode)</span>' +
                    '<span class="ui-prop-desc">Over Bluetooth, USB or Wi-Fi.</span></span>' + icon('chevron-right') + '</button>' +
                '<button type="button" class="ui-prop" data-radio-kind="benshi">' + icon('bluetooth', 'lead') +
                    '<span class="ui-prop-text"><span class="ui-prop-label">Benshi radio</span>' +
                    '<span class="ui-prop-desc">VHF/UHF handhelds with a Bluetooth KISS TNC, such as the Radtel RT-660, VGC VR-N76 and BTech UV-PRO. Needs an amateur radio licence.</span></span>' +
                    icon('chevron-right') + '</button>' +
                '</div>'
        });
        built.dialog.addEventListener('click', function(e) {
            var pick = e.target.closest && e.target.closest('[data-radio-kind]');
            if (!pick) return;
            built.close(null);
            if (pick.getAttribute('data-radio-kind') === 'benshi') B.openPicker();
            else if (typeof openRnodeModal === 'function') openRnodeModal('ble');
        });
    };

    // ------------------------------------------------------------------ the picker
    // Step one lists radios; step two is the form for the one picked.
    function radioTitle(r) { return r.nickname || r.name || 'Unnamed radio'; }
    function radioDesc(r) {
        var bits = [];
        if (r.nickname && r.name) bits.push(r.name);
        bits.push(r.in_range ? (r.rssi != null ? 'Nearby, ' + r.rssi + ' dBm' : 'Nearby') : 'Saved, not seen now');
        if (r.command_service === true) bits.push('Radio control available');
        if (r.iface_name) bits.push('Added');
        return bits.join(' · ');
    }
    function radioRow(r, i) {
        var badges = r.is_default ? ' <span class="ui-tag ui-tag--accent">Default</span>' : '';
        return '<button type="button" class="ui-prop" data-benshi-pick="' + i + '">' + icon('tower', 'lead') +
            '<span class="ui-prop-text"><span class="ui-prop-label">' + esc(radioTitle(r)) + badges + '</span>' +
            '<span class="ui-prop-desc">' + esc(radioDesc(r)) + '</span>' +
            '<span class="ui-prop-desc ui-hash" data-hash-off>' + esc(r.id) + '</span></span>' + icon('chevron-right') + '</button>';
    }
    function listHtml(p) {
        var head = '<label class="ui-prop"><span class="ui-prop-text"><span class="ui-prop-label">Only radios with radio control</span>' +
            '<span class="ui-prop-desc">Lists radios that offer the Benshi command service, for frequency and channel control later.</span></span>' +
            '<span class="ui-switch"><input type="checkbox" role="switch" data-benshi="control"' + (p.radioControl ? ' checked' : '') + '><span class="track"></span></span></label>';
        var body;
        if (p.scanning) body = '<p class="ui-status"><span class="ui-spin" aria-hidden="true"></span> Looking for radios nearby…</p>';
        else if (!p.radios.length) body = '<p class="ui-status">No radios found. Turn the radio on, turn on its KISS TNC, and disconnect it from its phone app. ' +
            'A radio paired with this device may only show up once it has been added.</p>';
        else body = '<div class="ui-group">' + p.radios.map(radioRow).join('') + '</div>';
        var err = p.error ? '<div class="ui-notice ui-notice--warning">' + icon('alert') + '<div class="ui-notice-body">' + esc(p.error) + '</div></div>' : '';
        return '<div class="ui-group">' + head + '</div>' + err + body;
    }
    function formHtml(p) {
        var r = p.radio || {}, f = p.form;
        var title = esc(radioTitle(r)) + (r.name && r.nickname ? ' <span class="ui-prop-desc">' + esc(r.name) + '</span>' : '');
        return '<p class="ui-status">' + title + '</p>' +
            '<div class="ui-field"><label class="ui-label" for="benshi-nickname">Nickname</label>' +
                '<input id="benshi-nickname" class="ui-input" data-benshi="nickname" maxlength="32" autocomplete="off" placeholder="' + esc(r.name || 'Radio') + '" value="' + esc(f.nickname) + '"></div>' +
            '<div class="ui-field"><label class="ui-label" for="benshi-callsign">Callsign</label>' +
                '<input id="benshi-callsign" class="ui-input ui-input--mono" data-benshi="callsign" maxlength="6" autocomplete="off" autocapitalize="characters" spellcheck="false" value="' + esc(f.callsign) + '">' +
                '<p class="ui-help">Your amateur radio callsign. The radio sends it with every packet.</p></div>' +
            '<div class="ui-field"><label class="ui-label" for="benshi-ssid">SSID</label>' +
                '<input id="benshi-ssid" class="ui-input" data-benshi="ssid" type="number" min="0" max="15" inputmode="numeric" value="' + esc(f.ssid) + '">' +
                '<p class="ui-help">0 to 15, to tell your stations apart.</p></div>' +
            '<div class="ui-group">' +
                '<label class="ui-prop"><span class="ui-prop-text"><span class="ui-prop-label">Default radio</span>' +
                    '<span class="ui-prop-desc">Other tools that ask for the default radio use this one.</span></span>' +
                    '<span class="ui-switch"><input type="checkbox" role="switch" data-benshi="default"' + (f.makeDefault ? ' checked' : '') + '><span class="track"></span></span></label>' +
                '<label class="ui-prop"><span class="ui-prop-text"><span class="ui-prop-label">Radio control</span>' +
                    '<span class="ui-prop-desc">Frequency and channel control over Bluetooth. Not available yet; this saves your choice.</span></span>' +
                    '<span class="ui-switch"><input type="checkbox" role="switch" data-benshi="radio-control"' + (f.radioControl ? ' checked' : '') + '><span class="track"></span></span></label>' +
            '</div>' +
            '<p class="ui-help">The first time it connects, the radio may ask to pair. Accept it on this device.</p>' +
            (p.formError ? '<p class="ui-error" role="alert">' + esc(p.formError) + '</p>' : '');
    }
    function footHtml(p) {
        if (p.step === 'form') {
            return (p.editing ? '' : '<button type="button" class="ui-btn ui-btn--quiet" data-benshi="back">Back</button>') +
                '<button type="button" class="ui-btn ui-btn--primary" data-benshi="save"' + (p.saving ? ' disabled' : '') + '>' +
                (p.saving ? '<span class="ui-spin" aria-hidden="true"></span>' : '') + (p.editing ? 'Save' : 'Add radio') + '</button>';
        }
        return '<button type="button" class="ui-btn" data-benshi="scan"' + (p.scanning ? ' disabled' : '') + '>Scan again</button>';
    }
    function paint() {
        if (!picker || !picker.built.isOpen()) return;
        var p = picker;
        p.built.body.innerHTML = p.step === 'form' ? formHtml(p) : listHtml(p);
        if (p.built.foot) p.built.foot.innerHTML = footHtml(p);
    }
    function scan() {
        if (!picker) return;
        var p = picker;
        p.scanning = true; p.error = '';
        paint();
        RS.invoke('scan_benshi_radios', { radioControl: !!p.radioControl }).then(function(reply) {
            if (picker !== p) return;
            p.radios = (reply && reply.radios) || [];
            p.error = reply && reply.error ? 'Bluetooth scan failed: ' + reply.error : '';
        }).catch(function(err) {
            if (picker !== p) return;
            p.radios = [];
            p.error = (err && err.message) || 'Could not scan for radios.';
        }).then(function() {
            if (picker !== p) return;
            p.scanning = false;
            paint();
        });
    }
    function readForm() {
        var q = function(k) { return picker.built.q('[data-benshi="' + k + '"]'); };
        var f = picker.form;
        f.nickname = q('nickname') ? q('nickname').value.trim() : f.nickname;
        f.callsign = q('callsign') ? q('callsign').value.trim().toUpperCase() : f.callsign;
        f.ssid = q('ssid') ? q('ssid').value.trim() : f.ssid;
        f.makeDefault = q('default') ? q('default').checked : f.makeDefault;
        f.radioControl = q('radio-control') ? q('radio-control').checked : f.radioControl;
        return f;
    }
    // The callsign used last, so a second radio needs none typed.
    function lastCallsign() {
        var c = configured().map(function(i) { return i.callsign || ''; }).filter(Boolean)[0];
        return c || '';
    }
    B.validate = function(f) {
        if (!CALLSIGN.test(f.callsign || '')) return 'Enter your callsign: one to six letters and digits.';
        var ssid = Number(f.ssid === '' ? 0 : f.ssid);
        if (!(ssid >= 0 && ssid <= 15 && Math.floor(ssid) === ssid)) return 'The SSID is a number from 0 to 15.';
        if ((f.nickname || '').length > 32) return 'Keep the nickname to 32 characters.';
        return '';
    };
    function save() {
        var p = picker, f = readForm();
        p.formError = B.validate(f);
        if (p.formError) { paint(); return; }
        p.saving = true; paint();
        var args = {
            id: p.radio.id,
            name: p.radio.name || null,
            nickname: f.nickname || null,
            callsign: f.callsign,
            ssid: Number(f.ssid === '' ? 0 : f.ssid),
            make_default: !!f.makeDefault,
            radio_control: !!f.radioControl
        };
        RS.invoke('add_benshi_radio', { args: args }).then(function(reply) {
            var name = (reply && reply.iface_name) || f.nickname || p.radio.name || 'Radio';
            p.built.close(null);
            toast(p.editing ? 'Saved ' + name + '.' : 'Added ' + name + '. Connecting…');
            startPolling();
            setTimeout(poll, 500);
            if (typeof refreshConfigInterfaces === 'function') refreshConfigInterfaces();
        }).catch(function(err) {
            if (picker !== p) return;
            p.saving = false;
            p.formError = (err && err.message) || 'Could not add the radio.';
            paint();
        });
    }
    function pick(radio) {
        var p = picker;
        var saved = radio.iface_name ? savedIface(radio.iface_name) : null;
        p.radio = radio;
        p.form = {
            nickname: radio.nickname || '',
            callsign: (saved && saved.callsign) || lastCallsign(),
            ssid: saved && saved.ssid != null ? String(saved.ssid) : '0',
            makeDefault: radio.is_default || !configured().length,
            radioControl: !!radio.radio_control
        };
        p.formError = '';
        p.step = 'form';
        paint();
        var first = p.built.q(p.form.callsign ? '[data-benshi="nickname"]' : '[data-benshi="callsign"]');
        if (first) try { first.focus({ preventScroll: true }); } catch (_) {}
    }
    function openDialog(title, state) {
        var built = K().dialog({ title: title, size: 'md', body: '', foot: ' ', onClose: function() { if (picker && picker.built === built) picker = null; } });
        picker = Object.assign({ built: built, step: 'list', radios: [], scanning: false, error: '', radioControl: false, form: null, formError: '', saving: false, editing: false }, state || {});
        built.dialog.addEventListener('click', function(e) {
            var el = e.target.closest && e.target.closest('[data-benshi-pick], [data-benshi]');
            if (!el || !picker) return;
            if (el.hasAttribute('data-benshi-pick')) { pick(picker.radios[Number(el.getAttribute('data-benshi-pick'))]); return; }
            var act = el.getAttribute('data-benshi');
            if (act === 'scan') scan();
            else if (act === 'back') { readForm(); picker.step = 'list'; paint(); }
            else if (act === 'save') save();
        });
        built.dialog.addEventListener('change', function(e) {
            var el = e.target;
            if (el && el.getAttribute && el.getAttribute('data-benshi') === 'control' && picker) { picker.radioControl = el.checked; scan(); }
        });
        built.dialog.addEventListener('keydown', function(e) {
            if (e.key === 'Enter' && picker && picker.step === 'form' && e.target && e.target.tagName === 'INPUT') { e.preventDefault(); save(); }
        });
        return picker;
    }
    B.openPicker = function() {
        if (!K() || typeof K().dialog !== 'function') return;
        openDialog('Add a Benshi radio');
        scan();
    };
    B.openEdit = function(name) {
        var iface = savedIface(name);
        if (!iface) { fail(null, name + ' isn’t saved any more. Remove it to disconnect, then add the radio again.'); return; }
        if (!K() || typeof K().dialog !== 'function') return;
        var p = openDialog('Edit ' + name, { editing: true, step: 'form' });
        // The saved radio's nickname and switches come from a scan's saved rows.
        p.radio = { id: iface.device, name: null, nickname: null, is_default: false, radio_control: false, iface_name: name };
        p.form = { nickname: name, callsign: iface.callsign || '', ssid: iface.ssid != null ? String(iface.ssid) : '0', makeDefault: false, radioControl: false };
        paint();
        RS.invoke('scan_benshi_radios', { radioControl: false }).then(function(reply) {
            if (picker !== p) return;
            var saved = ((reply && reply.radios) || []).filter(function(r) { return r.iface_name === name || r.id === iface.device; })[0];
            if (!saved) return;
            p.radio = saved;
            // Fill in only the switches the person hasn't touched, without
            // redrawing the form under their typing. The nickname field already
            // shows the interface's name, which is the nickname.
            var setSwitch = function(key, field, value) {
                var el = p.built.q('[data-benshi="' + key + '"]');
                if (!el || el.checked !== p.form[field]) return;
                p.form[field] = value;
                el.checked = value;
            };
            setSwitch('default', 'makeDefault', !!saved.is_default);
            setSwitch('radio-control', 'radioControl', !!saved.radio_control);
        }).catch(function() {});
    };

    // ------------------------------------------------------------------ remove
    B.remove = function(name) {
        var go = function(forget) {
            RS.invoke('remove_benshi_radio', { name: name, forget: !!forget }).then(function() {
                delete B.states[name];
                toast('Removed ' + name + '.');
                if (typeof refreshConfigInterfaces === 'function') refreshConfigInterfaces();
            }).catch(function(err) { fail(err, 'Could not remove the radio'); });
        };
        if (typeof rsConfirmWithCheckbox !== 'function') { go(false); return; }
        rsConfirmWithCheckbox({
            title: 'Remove ' + name + '?',
            message: 'Ratspeak Core disconnects from the radio and stops using it.',
            confirmText: 'Remove',
            danger: true,
            checkboxLabel: 'Also forget the radio',
            checkboxHelp: 'Drops its nickname and default setting. You can add it again from a scan.'
        }).then(function(result) {
            if (result && result.confirmed) go(result.checked);
        });
    };

    // Start watching once there are radios to watch.
    function boot() {
        if (configured().length) { startPolling(); poll(); }
    }
    B.onInterfaces = boot;
    if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
    else boot();
})();
