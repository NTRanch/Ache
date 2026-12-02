// ache-bridge.js — the ache reference script for XToys.
//
// Published in the ache repository per the Owner's Q6 ruling
// (ache growth programme, 2026-11-30): when the XToys provider was
// built, its reference script would publish in the ache repo.
//
// WHAT THIS FILE IS — AND IS NOT
// XToys scripts are assembled from blocks in the XToys editor; there
// is no importable text script format. This file is therefore the
// CONTRACT LOGIC of the script, written once, exactly, in
// JavaScript: reproduce it block-for-block in the editor (the
// wiring table in xtoys/README.md maps every operation below to the
// blocks that provide it), or run it as-is anywhere a JavaScript
// runtime hosts the adapter surface. The logic is the contract;
// the blocks are its transcription. If the two ever disagree, this
// file and DESIGN §5.2 govern.
//
// THE CONTRACT (ache → script, JSON objects with an `action` key)
//   ache_probe        { probe }                       → answer ache_probe_reply
//   ache_function     { device, feature, strength, duration_ms }
//   ache_pattern_step { device, feature, strength }
//   ache_stop         { stop, device? }               → zero + answer ache_stop_ack
//   ache_heartbeat    {}
// THE CONTRACT (script → ache)
//   ache_probe_reply  { probe, toys: [{ slug, block, connected }] }
//   ache_stop_ack     { stop }
//
// SAFETY SHAPE — the script side of ache's invariants:
// - Strengths arrive as 0..100 percents, already gated by ache's
//   pure decide() gate (armed, ceiling-checked, duration-bounded).
//   The script applies them as-is; it never invents output.
// - Every function carries `duration_ms`: the block auto-zeroes at
//   expiry even if ache dies mid-command (defence in depth — ache
//   also schedules its own stop).
// - Heartbeat dead-man: while any output is active, if ache's
//   heartbeats cease for DEAD_MAN_MS the script zeroes EVERYTHING.
//   A dead ache, a dead relay, or a dead tab each end output.
// - A stop zeroes immediately and is always acked — including a
//   stop for output the script does not believe is running. The ack
//   means "zeroed", never "was running".
// - Pattern steps carry no duration: ache steps them and closes
//   with a device stop. A step-driven block that hears nothing for
//   STEP_STALE_MS zeroes itself (the heartbeat dead-man is the
//   outer bound; this is the per-block one).
// - Nothing resumes: after any zero, output starts only from a new
//   ache_function / ache_pattern_step message.
//
// The one weakening this route carries, stated plainly (DESIGN
// §5.2): ache's stop is a synchronous zero on its local routes.
// Here the stop crosses XToys' cloud relay and this script's tab,
// so what ache can honestly claim is synchronous DISPATCH with
// acknowledged zero. This script's part of that bargain is: ack
// only after the zero is applied, and keep the dead-man armed so
// an unacknowledged stop still ends output inside the window.

'use strict';

// ------------------------------------------------------------------
// Configuration the wiring fills in (xtoys/README.md, step 3).
//
// One entry per toy block this script drives. `slug` is the id ache
// and the script agree on — it must match the slug of an
// [[xtoys.device]] declaration in ache's config, letter for letter.
// `features` maps ache's unified feature names to the block's own
// channel names; a feature absent from the map is not driven (ache
// refuses it by name on its side when undeclared; here an unmapped
// feature in a message is ignored and counted, never guessed at).
// ------------------------------------------------------------------
const TOYS = [
  // { slug: 'lush-4', block: 'Vibrator', features: { Vibrate: 'intensity' } },
];

// How long ache's heartbeats may stay silent, while output is
// active, before the dead-man zeroes everything. ache beats inside
// its watchdog window (default watchdog 5 s → a beat at most every
// 2 s); 6000 ms is three missed beats at that cadence. If the
// operator raises ache's watchdog_secs, raise this with it: the
// rule is dead-man > 3 × (0.4 × watchdog_secs), in milliseconds.
const DEAD_MAN_MS = 6000;

// A step-driven block that hears nothing for this long zeroes
// itself. Must exceed the longest pattern interval ache will be
// asked to run (ache patterns run above 100 ms; 10 s is generous).
const STEP_STALE_MS = 10000;

// How often the janitor (dead-man + stale + expiry checks) runs.
const JANITOR_MS = 250;

// ------------------------------------------------------------------
// The bridge. `adapter` is the surface the block wiring provides:
//
//   adapter.listToys()      → [{ slug, block, connected }]
//                             the toy blocks in this session
//   adapter.set(slug, channel, percent)
//                             set one channel of one block, 0..100
//   adapter.zeroToy(slug)   zero every channel of one block
//   adapter.zeroAll()       zero every block this script drives
//   adapter.send(message)   one outbound webhook message (object)
//   adapter.now()           milliseconds, monotonic
//   adapter.every(ms, fn)   recurring timer; returns a handle
//
// The bridge is a pure state machine over that surface, so it can
// be exercised in any JS runtime with a fake adapter.
// ------------------------------------------------------------------
function createBridge(adapter, toys) {
  const bySlug = new Map();
  for (const toy of toys) bySlug.set(toy.slug, toy);

  // Per-block live output: { expiry: ms|null, stepDriven: bool,
  // lastCommand: ms }. Absent = zero.
  const live = new Map();
  let lastHeartbeat = null; // ms; null until the first heartbeat
  let ignored = 0;          // messages for unknown slugs/features

  function channels(toy, feature) {
    return toy && toy.features ? toy.features[feature] : undefined;
  }

  function zeroToy(slug) {
    adapter.zeroToy(slug);
    live.delete(slug);
  }

  function zeroAll() {
    adapter.zeroAll();
    live.clear();
  }

  function onProbe(message) {
    const hosted = adapter.listToys();
    const toysReply = [];
    for (const toy of toys) {
      const found = hosted.find((h) => h.slug === toy.slug);
      toysReply.push({
        slug: toy.slug,
        block: found ? found.block : toy.block || null,
        connected: Boolean(found && found.connected),
      });
    }
    adapter.send({
      action: 'ache_probe_reply',
      probe: message.probe,
      toys: toysReply,
    });
  }

  function onFunction(message) {
    const toy = bySlug.get(message.device);
    const channel = channels(toy, message.feature);
    if (!toy || channel === undefined) {
      ignored += 1;
      return;
    }
    const strength = Math.max(0, Math.min(100, message.strength | 0));
    adapter.set(toy.slug, channel, strength);
    if (strength === 0) {
      live.delete(toy.slug);
      return;
    }
    // Messages from this ache carry `duration_ms`; a `seconds`
    // field is honoured as a fallback for older senders.
    const durationMs = Math.max(1, message.duration_ms ?? (message.seconds ?? 1) * 1000);
    live.set(toy.slug, {
      expiry: adapter.now() + durationMs,
      stepDriven: false,
      lastCommand: adapter.now(),
    });
  }

  function onPatternStep(message) {
    const toy = bySlug.get(message.device);
    const channel = channels(toy, message.feature);
    if (!toy || channel === undefined) {
      ignored += 1;
      return;
    }
    const strength = Math.max(0, Math.min(100, message.strength | 0));
    adapter.set(toy.slug, channel, strength);
    if (strength === 0) {
      live.delete(toy.slug);
      return;
    }
    live.set(toy.slug, {
      expiry: null,
      stepDriven: true,
      lastCommand: adapter.now(),
    });
  }

  function onStop(message) {
    if (typeof message.device === 'string' && message.device !== '') {
      zeroToy(message.device);
    } else {
      zeroAll();
    }
    // Ack AFTER the zero is applied. The ack means "zeroed" —
    // including when nothing was running.
    adapter.send({ action: 'ache_stop_ack', stop: message.stop });
  }

  function onHeartbeat() {
    lastHeartbeat = adapter.now();
  }

  function janitor() {
    const now = adapter.now();
    // Expiry + staleness, per block.
    for (const [slug, state] of Array.from(live.entries())) {
      if (state.expiry !== null && now >= state.expiry) {
        zeroToy(slug);
      } else if (state.stepDriven && now - state.lastCommand > STEP_STALE_MS) {
        zeroToy(slug);
      }
    }
    // The dead-man: output active + heartbeats silent too long.
    // (No heartbeat ever received also counts: output that starts
    // without ache's heartbeat stream is not babysat forever — the
    // function's own expiry still bounds it, and a step-driven
    // block falls to the stale rule above.)
    if (
      live.size > 0 &&
      lastHeartbeat !== null &&
      now - lastHeartbeat > DEAD_MAN_MS
    ) {
      zeroAll();
    }
  }

  adapter.every(JANITOR_MS, janitor);

  return {
    // Feed every inbound webhook message here.
    onMessage(message) {
      if (!message || typeof message.action !== 'string') return;
      switch (message.action) {
        case 'ache_probe': onProbe(message); break;
        case 'ache_function': onFunction(message); break;
        case 'ache_pattern_step': onPatternStep(message); break;
        case 'ache_stop': onStop(message); break;
        case 'ache_heartbeat': onHeartbeat(); break;
        default: break; // not ache's vocabulary; not ours to act on
      }
    },
    // Diagnostics for the wiring guide's verification step.
    state() {
      return {
        live: Array.from(live.keys()),
        lastHeartbeat,
        ignored,
      };
    },
  };
}

// Exported for any JS host that wants the logic as-is; the block
// transcription in the editor follows the same shape.
if (typeof module !== 'undefined' && module.exports) {
  module.exports = { createBridge, TOYS, DEAD_MAN_MS, STEP_STALE_MS };
}
