#!/usr/bin/env node
// Benshi radios, run from the shipped benshi_radio.js against a stub kit: Add a radio
// asks which kind, the picker lists what the host found, picking one fills the form
// (with the callsign used before), the form refuses a bad callsign or SSID, Add sends
// what the host's add_benshi_radio reads, and Remove can also forget the radio.
'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '..', '..', 'dashboard', 'static', 'js', 'benshi_radio.js'), 'utf8');

// A dialog whose body and foot are strings, with inputs read back from the last paint.
function kit(log) {
    return {
        icon: name => '<i data-icon="' + name + '"></i>',
        dialog(opts) {
            const listeners = {};
            const box = {
                body: { innerHTML: opts.body || '' },
                foot: { innerHTML: opts.foot || '' },
                values: {},
                open: true,
            };
            const field = key => {
                const html = box.body.innerHTML;
                const m = new RegExp('data-benshi="' + key + '"([^>]*)>').exec(html);
                if (!m) return null;
                const attrs = m[1];
                const value = (/value="([^"]*)"/.exec(attrs) || [])[1] || '';
                return {
                    get value() { return key in box.values ? box.values[key] : value; },
                    set value(v) { box.values[key] = v; },
                    get checked() { return key in box.values ? !!box.values[key] : / checked/.test(attrs); },
                    set checked(v) { box.values[key] = !!v; },
                    focus() {},
                };
            };
            const built = {
                dialog: { addEventListener: (type, f) => { listeners[type] = f; } },
                body: box.body,
                foot: box.foot,
                close: () => { box.open = false; if (opts.onClose) opts.onClose(null); },
                isOpen: () => box.open,
                q: sel => {
                    const m = /data-benshi="([^"]+)"/.exec(sel);
                    return m ? field(m[1]) : null;
                },
                // Test helpers.
                title: opts.title,
                click(attr, value) {
                    const target = {
                        hasAttribute: a => a === attr,
                        getAttribute: a => (a === attr ? value : null),
                    };
                    listeners.click({ target: { closest: () => target } });
                },
                set(key, value) { box.values[key] = value; },
            };
            log.push(built);
            return built;
        },
    };
}

function load(opts) {
    opts = opts || {};
    const dialogs = [], invoked = [], toasts = [], opened = [];
    const replies = Object.assign({
        scan_benshi_radios: { radios: [] },
        add_benshi_radio: { queued: true, iface_name: 'Base' },
        remove_benshi_radio: { queued: true },
        api_benshi_radio_states: { radios: [] },
    }, opts.replies || {});
    const context = {
        console, Object, Array, JSON, Math, Number, String, Promise, RegExp,
        setTimeout: () => 1, setInterval: () => 1,
        document: { readyState: 'complete', visibilityState: 'visible', addEventListener() {} },
        escapeHtml: v => String(v).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;'),
        showToast: (msg, tone) => toasts.push([msg, tone]),
        openRnodeModal: mode => opened.push(['rnode', mode]),
        refreshConfigInterfaces: () => opened.push(['refresh']),
        rsConfirmWithCheckbox: () => Promise.resolve(opts.confirm || { confirmed: true, checked: false }),
        _cachedConfigIfaces: { benshi: opts.benshi || [] },
    };
    context.window = context;
    context.RS = {
        kit: kit(dialogs),
        invoke(name, args) {
            invoked.push([name, args === undefined ? undefined : JSON.parse(JSON.stringify(args))]);
            const reply = replies[name];
            return reply instanceof Error ? Promise.reject(reply) : Promise.resolve(reply);
        },
    };
    vm.createContext(context);
    vm.runInContext(source, context);
    return { B: context.RS.benshi, dialogs, invoked, toasts, opened, context };
}
const tick = () => new Promise(resolve => setImmediate(resolve));

(async function() {
    // Add a radio asks LoRa or Benshi; LoRa opens the RNode setup as before.
    {
        const t = load();
        t.B.openChooser();
        assert.equal(t.dialogs[0].title, 'Add a radio');
        assert.match(t.dialogs[0].body.innerHTML, /LoRa radio \(RNode\)/);
        assert.match(t.dialogs[0].body.innerHTML, /Benshi radio/);
        t.dialogs[0].click('data-radio-kind', 'rnode');
        assert.deepEqual(JSON.parse(JSON.stringify(t.opened)), [['rnode', 'ble']]);
        t.B.openChooser();
        t.dialogs[1].click('data-radio-kind', 'benshi');
        assert.equal(t.dialogs[2].title, 'Add a Benshi radio');
        assert.deepEqual(t.invoked[0], ['scan_benshi_radios', { radioControl: false }]);
    }

    // The picker lists the host's rows: default first, nicknames, saved-not-seen; an empty scan explains.
    const radios = [
        { id: 'AAAA-1111', name: 'RT-660', nickname: 'Base', in_range: true, rssi: -61, command_service: true, saved: true, is_default: true, radio_control: false, iface_name: 'Base' },
        { id: 'BBBB-2222', name: 'RT-6', in_range: true, rssi: -80, saved: false, is_default: false, radio_control: false },
        { id: 'CCCC-3333', name: 'UV-PRO', in_range: false, saved: true, is_default: false, radio_control: false },
    ];
    {
        const t = load({ replies: { scan_benshi_radios: { radios: radios } } });
        t.B.openPicker();
        const d = t.dialogs[0];
        assert.match(d.body.innerHTML, /Looking for radios nearby/);
        await tick();
        const html = d.body.innerHTML;
        assert.match(html, /Base <span class="ui-tag ui-tag--accent">Default<\/span>/);
        assert.match(html, /RT-660 · Nearby, -61 dBm · Radio control available · Added/);
        assert.match(html, /RT-6<\/span>/);
        assert.match(html, /UV-PRO/);
        assert.match(html, /Saved, not seen now/);
        assert.match(html, /AAAA-1111/);
        assert.match(d.foot.innerHTML, /Scan again/);

        const empty = load();
        empty.B.openPicker();
        await tick();
        assert.match(empty.dialogs[0].body.innerHTML, /No radios found/);

        const failed = load({ replies: { scan_benshi_radios: { radios: [], error: 'Bluetooth is off' } } });
        failed.B.openPicker();
        await tick();
        assert.match(failed.dialogs[0].body.innerHTML, /Bluetooth scan failed: Bluetooth is off/);
    }

    // Validation: callsigns are one to six letters and digits; SSIDs 0 to 15.
    {
        const t = load();
        const ok = { callsign: 'VE3ABC', ssid: '7', nickname: 'Base' };
        assert.equal(t.B.validate(ok), '');
        assert.equal(t.B.validate(Object.assign({}, ok, { ssid: '' })), '');
        assert.match(t.B.validate(Object.assign({}, ok, { callsign: '' })), /callsign/);
        assert.match(t.B.validate(Object.assign({}, ok, { callsign: 'VE3ABCD' })), /callsign/);
        assert.match(t.B.validate(Object.assign({}, ok, { callsign: 'VE3-1' })), /callsign/);
        assert.match(t.B.validate(Object.assign({}, ok, { ssid: '16' })), /SSID/);
        assert.match(t.B.validate(Object.assign({}, ok, { ssid: '1.5' })), /SSID/);
    }

    // Picking a new radio fills the form with the callsign used before and makes it the
    // default only when it's the first; Add sends what the host reads.
    {
        const t = load({
            replies: { scan_benshi_radios: { radios: radios }, add_benshi_radio: { queued: true, iface_name: 'Shack' } },
            benshi: [{ name: 'Base', type: 'BenshiKISSInterface', device: 'AAAA-1111', callsign: 'VE3ABC', ssid: '7' }],
        });
        t.B.openPicker();
        await tick();
        const d = t.dialogs[0];
        d.click('data-benshi-pick', '1');
        assert.match(d.body.innerHTML, /data-benshi="callsign"[^>]*value="VE3ABC"/);
        assert.match(d.body.innerHTML, /data-benshi="ssid"[^>]*value="0"/);
        assert.doesNotMatch(d.body.innerHTML, /data-benshi="default" checked/);
        assert.match(d.foot.innerHTML, /Add radio/);

        d.set('callsign', 've3x!');
        d.click('data-benshi', 'save');
        assert.match(d.body.innerHTML, /role="alert">Enter your callsign/);
        assert.equal(t.invoked.filter(c => c[0] === 'add_benshi_radio').length, 0, 'nothing sent with a bad callsign');

        d.set('callsign', 've3xyz');
        d.set('nickname', 'Shack');
        d.set('ssid', '2');
        d.set('default', true);
        d.click('data-benshi', 'save');
        await tick();
        const add = t.invoked.filter(c => c[0] === 'add_benshi_radio')[0];
        assert.deepEqual(JSON.parse(JSON.stringify(add[1])), {
            args: { id: 'BBBB-2222', name: 'RT-6', nickname: 'Shack', callsign: 'VE3XYZ', ssid: 2, make_default: true, radio_control: false }
        });
        assert.equal(d.isOpen(), false);
        assert.deepEqual(t.toasts[0], ['Added Shack. Connecting…', 'toast-success']);
        assert.deepEqual(JSON.parse(JSON.stringify(t.opened)), [['refresh']]);
    }

    // The first radio is the default unless turned off; Back returns to the list.
    {
        const t = load({ replies: { scan_benshi_radios: { radios: radios } } });
        t.B.openPicker();
        await tick();
        const d = t.dialogs[0];
        d.click('data-benshi-pick', '1');
        assert.match(d.body.innerHTML, /data-benshi="default" checked/);
        assert.match(d.body.innerHTML, /data-benshi="callsign"[^>]*value=""/);
        d.click('data-benshi', 'back');
        assert.match(d.body.innerHTML, /data-benshi-pick="0"/);
    }

    // A refused add keeps the form open with the host's words.
    {
        const t = load({ replies: { scan_benshi_radios: { radios: radios }, add_benshi_radio: new Error('Another connection is already called “Base”.') } });
        t.B.openPicker();
        await tick();
        const d = t.dialogs[0];
        d.click('data-benshi-pick', '1');
        d.set('callsign', 'VE3ABC');
        d.click('data-benshi', 'save');
        await tick();
        assert.equal(d.isOpen(), true);
        assert.match(d.body.innerHTML, /Another connection is already called “Base”/);
    }

    // Edit opens the form for a saved radio's interface and fills its switches from the scan's
    // saved row, keeping a nickname typed while the scan ran.
    {
        const t = load({
            replies: { scan_benshi_radios: { radios: radios }, add_benshi_radio: { queued: true, iface_name: 'Car' } },
            benshi: [{ name: 'Base', type: 'BenshiKISSInterface', device: 'AAAA-1111', callsign: 'VE3ABC', ssid: '7' }],
        });
        t.B.openEdit('Base');
        const d = t.dialogs[0];
        assert.equal(d.title, 'Edit Base');
        assert.match(d.body.innerHTML, /data-benshi="callsign"[^>]*value="VE3ABC"/);
        assert.match(d.body.innerHTML, /data-benshi="ssid"[^>]*value="7"/);
        assert.doesNotMatch(d.foot.innerHTML, /Back/);
        assert.match(d.foot.innerHTML, />Save</);
        d.set('nickname', 'Car');
        await tick();
        d.click('data-benshi', 'save');
        await tick();
        const sent = t.invoked.filter(c => c[0] === 'add_benshi_radio')[0][1].args;
        assert.equal(sent.nickname, 'Car');
        assert.equal(sent.make_default, true);
    }

    // Remove asks first, and can forget the radio too.
    {
        const t = load({ confirm: { confirmed: true, checked: true } });
        t.B.remove('Base');
        await tick(); await tick();
        assert.deepEqual(t.invoked[0], ['remove_benshi_radio', { name: 'Base', forget: true }]);
        const kept = load({ confirm: { confirmed: false, checked: false } });
        kept.B.remove('Base');
        await tick(); await tick();
        assert.equal(kept.invoked.length, 0);
    }

    // Link states: the words a row shows and which ones need the person.
    {
        const t = load();
        assert.equal(t.B.words({ state: 'searching' }), 'Looking for the radio…');
        assert.equal(t.B.words({ state: 'transmit_stuck' }), 'Not transmitting');
        assert.equal(t.B.trouble({ state: 'transmit_stuck' }), true);
        assert.equal(t.B.trouble({ state: 'offline' }), true);
        assert.equal(t.B.trouble({ state: 'online' }), false);
    }

    // States are polled only while there are Benshi radios, and kept by name.
    {
        const none = load();
        none.B.poll();
        assert.equal(none.invoked.length, 0);
        const t = load({
            benshi: [{ name: 'Base', type: 'BenshiKISSInterface', device: 'AAAA-1111', callsign: 'VE3ABC', ssid: '0' }],
            replies: { api_benshi_radio_states: { radios: [{ name: 'Base', state: 'online', status: true }] } },
        });
        await tick();
        assert.equal(t.B.stateFor('Base').state, 'online');
        assert.equal(t.B.stateFor('Other'), null);
    }

    console.log('test_benshi_radio: ok');
})().catch(err => { console.error(err); process.exit(1); });
