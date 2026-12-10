//! The MCP Apps surface (SEP-1865, `io.modelcontextprotocol/ui`).
//!
//! One read-only App: the device + program status board. The
//! server advertises the Apps extension in its capabilities,
//! declares the board as an ordinary `ui://` resource carrying
//! the Apps MIME type, and links it from `ache_devices` via the
//! tool's `_meta.ui.resourceUri`. The HTML is a single
//! self-contained file (no external origins — the resource's
//! `_meta.ui.csp` allows none) rendered at read time from a live
//! snapshot of the same read-only state the status tools serve:
//! `lovense_status`, `ache_devices`, `lovense_toys`, and the
//! loaded/running program state.
//!
//! The App is a READ surface only. It carries no arm/disarm and
//! no function call: the page's bridge refresh asks the host to
//! call `ache_devices` (a read-only tool) and nothing else. Every
//! output still goes through the ordinary tool surface and the
//! one `decide()` gate, exactly as before.
//!
//! Graceful degradation is structural, not a fallback path:
//! `ache_devices` (and every other tool) keeps returning its
//! complete result as ordinary text whether or not the client
//! declared the extension. The App is an enhancement for hosts
//! that render it, never the only path to the data.
//!
//! Render bound: a resource read performs exactly the discovery
//! the read-only tools themselves perform (the Lovense provider's
//! one `GetToys` request on a real transport; fixture reads under
//! mock). It spawns no sessions, arms nothing, and causes no
//! output.

use rmcp::model::{MetaObject, Resource};
use serde_json::{Map, Value, json};

/// The Apps extension identifier (SEP-1865).
pub const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";

/// The one Apps resource this server serves.
pub const STATUS_BOARD_URI: &str = "ui://ache/status-board";

/// The Apps profile MIME type the board is served as.
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// The settings object advertised for the extension: the MIME
/// types this server can serve as Apps.
pub fn extension_settings() -> Map<String, Value> {
    let mut settings = Map::new();
    settings.insert(
        "mimeTypes".to_string(),
        json!(["text/html;profile=mcp-app"]),
    );
    settings
}

/// The resource-level `_meta` for the board: the Apps `ui`
/// object. The page is fully self-contained, so the CSP allows
/// no external origins of any kind and no host permissions are
/// requested.
pub fn resource_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert(
        "ui".to_string(),
        json!({
            "csp": {
                "connectDomains": [],
                "resourceDomains": [],
                "frameDomains": [],
                "baseUriDomains": [],
            },
            "permissions": {},
        }),
    );
    meta
}

/// The tool-level `_meta` linking a tool to its App resource.
pub fn tool_ui_meta() -> MetaObject {
    let mut meta = MetaObject::new();
    meta.insert("ui".to_string(), json!({"resourceUri": STATUS_BOARD_URI}));
    meta
}

/// The status board as a listable resource.
pub fn board_resource() -> Resource {
    let mut resource = Resource::new(STATUS_BOARD_URI, "status-board");
    resource.title = Some("Device + program status board".to_string());
    resource.description = Some(
        "Ache's connected devices and loaded/running program state rendered as an \
         MCP App: server state, arm latch, ceiling, every device across every \
         provider with its capabilities, the Lovense toys, and the program \
         library. Read-only: it arms nothing and causes no output. The same \
         state is available as ordinary text from the ache_devices, \
         lovense_status, and lovense_toys tools."
            .to_string(),
    );
    resource.mime_type = Some(APP_MIME_TYPE.to_string());
    resource.meta = Some(resource_ui_meta());
    resource
}

/// Render the status-board HTML from a live snapshot payload
/// (the value `Server::app_snapshot` builds at read time).
pub fn render_board(payload: &Value) -> String {
    embed_payload(payload)
}

/// Embed a JSON payload in the page. The payload rides in a
/// `application/json` script block; `<` is escaped so a device
/// name or error string can never close the block early.
fn embed_payload(payload: &Value) -> String {
    let raw = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let safe = raw.replace('<', "\\u003c");
    PAGE.replace("__BOARD_PAYLOAD__", &safe)
}

const PAGE: &str = r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Ache — device + program status</title>
<style>
  body { font-family: system-ui, sans-serif; margin: 1rem; color: #1a1a1a; }
  h1 { font-size: 1.15rem; margin: 0 0 .25rem; }
  h2 { font-size: 1rem; margin: 1.1rem 0 .4rem; }
  .sub { color: #555; font-size: .85rem; margin-bottom: .75rem; }
  .chips { display: flex; flex-wrap: wrap; gap: .4rem; margin-bottom: .9rem; }
  .chip { border: 1px solid #bbb; border-radius: 999px; padding: .15rem .6rem; font-size: .8rem; }
  .on { color: #146c2e; }
  .off { color: #b3261e; }
  table { border-collapse: collapse; width: 100%; font-size: .85rem; }
  th, td { border-bottom: 1px solid #ddd; text-align: left; padding: .3rem .45rem; vertical-align: top; }
  .caps { color: #666; font-size: .78rem; }
  .empty { color: #555; font-size: .85rem; }
  ul { font-size: .85rem; }
</style>
</head>
<body>
<h1>Device + program status</h1>
<div class="sub" id="sub">Loading status…</div>
<div class="chips" id="chips"></div>
<h2>Devices</h2>
<table>
  <thead><tr><th>Device</th><th>Provider</th><th>Battery</th><th>Capabilities</th></tr></thead>
  <tbody id="devices"></tbody>
</table>
<h2>Lovense toys</h2>
<div id="toys"></div>
<h2>Programs</h2>
<div id="programs"></div>
<script type="application/json" id="board-data">__BOARD_PAYLOAD__</script>
<script>
"use strict";
function esc(s) {
  return String(s == null ? "" : s).replace(/[&<>"']/g, function (c) {
    return {"&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"}[c];
  });
}
function render(payload) {
  var status = payload.status || {};
  var devices = payload.devices || {};
  var toys = payload.toys || {};
  var library = payload.library || {};
  document.getElementById("sub").textContent =
    "state " + (status.state || "?") + " · transport " + (status.transport || "?") +
    " · target " + (status.target || "none");
  var chips = document.getElementById("chips");
  chips.innerHTML = "";
  [
    ["armed", status.armed], ["output active", status.output_active],
    ["ceiling", status.intensity_ceiling], ["watchdog (s)", status.watchdog_secs],
    ["session", status.session_health], ["score running", status.score_running]
  ].forEach(function (pair) {
    var span = document.createElement("span");
    span.className = "chip";
    span.textContent = pair[0] + ": " + pair[1];
    chips.appendChild(span);
  });
  var tbody = document.getElementById("devices");
  tbody.innerHTML = "";
  var list = devices.devices || [];
  if (!list.length) {
    var tr = document.createElement("tr");
    tr.innerHTML = '<td colspan="4" class="empty">No devices reported.</td>';
    tbody.appendChild(tr);
  }
  list.forEach(function (d) {
    var caps = (d.capabilities || []).map(function (c) {
      return c.feature + (c.max == null ? "" : " ≤" + c.max);
    }).join(", ");
    var marks = (d.class_marks || []).join(", ");
    var tr = document.createElement("tr");
    tr.innerHTML =
      "<td>" + esc(d.name || d.id) + '<div class="caps">' + esc(d.id || "") +
        (marks ? " · " + esc(marks) : "") + "</div></td>" +
      "<td>" + esc(d.provider || "") + "</td>" +
      "<td>" + (d.battery == null ? "" : esc(d.battery)) + "</td>" +
      '<td class="caps">' + esc(caps) + "</td>";
    tbody.appendChild(tr);
  });
  var toysBox = document.getElementById("toys");
  var toyList = toys.toys || [];
  if (!toyList.length) {
    toysBox.innerHTML = '<div class="empty">No Lovense toys reported.</div>';
  } else {
    var ul = document.createElement("ul");
    toyList.forEach(function (t) {
      var li = document.createElement("li");
      li.textContent = (t.name || t.id || "?") + (t.id ? " (" + t.id + ")" : "");
      ul.appendChild(li);
    });
    toysBox.innerHTML = "";
    toysBox.appendChild(ul);
  }
  var progBox = document.getElementById("programs");
  var loaded = [];
  ["patterns", "packs", "automations", "sessions"].forEach(function (kind) {
    (library[kind] || []).forEach(function (id) { loaded.push(kind + ": " + id); });
  });
  var prog = status.program;
  var lines = [];
  if (prog) {
    lines.push("last/current program: " + (prog.id || prog.session || "?") +
      " — running: " + (prog.running ? "yes" : "no"));
  } else {
    lines.push("No program has run this session.");
  }
  lines.push(loaded.length ? "loaded: " + loaded.join("; ") : "library: nothing loaded beyond the seed library state above");
  progBox.innerHTML = "";
  lines.forEach(function (line) {
    var div = document.createElement("div");
    div.textContent = line;
    progBox.appendChild(div);
  });
}
var initial = JSON.parse(document.getElementById("board-data").textContent);
render(initial);
// MCP Apps bridge (SEP-1865): when a host renders this page, it
// answers ui/initialize over postMessage; the app then sends the
// ui/notifications/initialized notification the lifecycle
// requires and may ask the host to call ache_devices (read-only)
// and push the fresh result back as
// ui/notifications/tool-result. If no host answers, the embedded
// snapshot above stands — degradation is the default. The bridge
// never calls an output or arm tool.
(function () {
  if (window.parent === window) return;
  var nextId = 1;
  var pending = {};
  window.addEventListener("message", function (ev) {
    var msg = ev.data;
    if (!msg || msg.jsonrpc !== "2.0") return;
    if (msg.id != null && pending[msg.id]) {
      var done = pending[msg.id];
      delete pending[msg.id];
      done(msg.result);
    } else if (msg.method === "ui/notifications/tool-result") {
      var content = (msg.params && msg.params.content) || [];
      for (var i = 0; i < content.length; i++) {
        if (content[i].type === "text") {
          try {
            var fresh = JSON.parse(content[i].text);
            render({status: initial.status, devices: fresh, toys: initial.toys, library: initial.library});
          } catch (e) { /* keep the embedded snapshot */ }
        }
      }
    }
  });
  function send(method, params) {
    return new Promise(function (resolve) {
      var id = nextId++;
      pending[id] = resolve;
      window.parent.postMessage({jsonrpc: "2.0", id: id, method: method, params: params}, "*");
    });
  }
  function notify(method, params) {
    window.parent.postMessage({jsonrpc: "2.0", method: method, params: params}, "*");
  }
  send("ui/initialize", {
    protocolVersion: "2026-01-26",
    appInfo: {name: "ache-status-board", version: "1"},
    appCapabilities: {}
  }).then(function () {
    notify("ui/notifications/initialized", {});
    return send("tools/call", {name: "ache_devices", arguments: {}});
  }).then(function (result) {
    var content = (result && result.content) || [];
    for (var i = 0; i < content.length; i++) {
      if (content[i].type === "text") {
        try {
          var fresh = JSON.parse(content[i].text);
          render({status: initial.status, devices: fresh, toys: initial.toys, library: initial.library});
        } catch (e) { /* keep the embedded snapshot */ }
      }
    }
  }).catch(function () { /* embedded snapshot stands */ });
})();
</script>
</body>
</html>
"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_cannot_close_the_script_block() {
        let payload = json!({"x": "</script><script>alert(1)</script>"});
        let page = embed_payload(&payload);
        // The only literal closing script tags are the template's own two.
        assert_eq!(page.matches("</script>").count(), 2);
        assert!(page.contains("\\u003c/script>"));
    }

    #[test]
    fn board_resource_carries_the_apps_shape() {
        let resource = board_resource();
        assert_eq!(resource.uri, STATUS_BOARD_URI);
        assert_eq!(resource.mime_type.as_deref(), Some(APP_MIME_TYPE));
        let meta = resource.meta.expect("resource _meta");
        let ui = meta.get("ui").expect("ui object");
        assert_eq!(ui["csp"]["connectDomains"], json!([]));
        assert_eq!(ui["csp"]["resourceDomains"], json!([]));
        assert_eq!(ui["csp"]["frameDomains"], json!([]));
        assert_eq!(ui["csp"]["baseUriDomains"], json!([]));
        assert_eq!(ui["permissions"], json!({}));
    }

    #[test]
    fn extension_settings_name_the_apps_mime_type() {
        let settings = extension_settings();
        assert_eq!(settings["mimeTypes"], json!([APP_MIME_TYPE]));
    }
}
