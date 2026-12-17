// Grimoire browser extension — background script.
//
// Turns "the tab I'm looking at" into an input Grimoire's importer understands
// (arXiv ID, DOI, PubMed ID, or a direct PDF URL) and hands it to the local
// `grimoire browser host` process over native messaging. It also marks the
// toolbar icon with ✓ on papers already in the library and answers address-bar
// searches (`g`, then a space). Nothing is uploaded to any server; every
// request goes straight to the binary on your machine.

// Firefox/Safari expose promise-based `browser.*`; Chrome/Edge/Brave expose
// `chrome.*`. One alias keeps the logic identical across engines.
const api = (typeof browser !== "undefined") ? browser : chrome;

// Must match `HOST_NAME` in src/browser_host.rs and the installed manifest.
const HOST = "com.grimoire.host";

// Reduce a page URL to the most specific identifier Grimoire can import. The CLI
// already recognizes all of these, so we mostly pass the URL through and only
// special-case a few hosts where the bare ID is cleaner/more reliable.
function resolveInput(rawUrl) {
  let url;
  try {
    url = new URL(rawUrl);
  } catch {
    return rawUrl;
  }
  const host = url.hostname.replace(/^www\./, "");
  const path = url.pathname;

  // arXiv: /abs/1706.03762, /pdf/1706.03762v3 → bare ID
  if (host.endsWith("arxiv.org")) {
    const m = path.match(/\/(?:abs|pdf)\/([0-9]{4}\.[0-9]{4,5})(v[0-9]+)?/);
    if (m) return m[1];
  }
  // doi.org / dx.doi.org → the DOI itself (grimoire prefers content negotiation)
  if (host === "doi.org" || host === "dx.doi.org") {
    return decodeURIComponent(path.replace(/^\//, ""));
  }
  // PubMed: /12345678  → PMID; PMC: /articles/PMC123456/ → PMCID
  if (host === "pubmed.ncbi.nlm.nih.gov") {
    const m = path.match(/\/(\d+)/);
    if (m) return m[1];
  }
  if (host === "pmc.ncbi.nlm.nih.gov" || host.endsWith("ncbi.nlm.nih.gov")) {
    const m = path.match(/PMC(\d+)/i);
    if (m) return "PMC" + m[1];
  }
  // A DOI embedded anywhere in the path (e.g. publisher landing pages).
  const doi = rawUrl.match(/10\.\d{4,9}\/[^\s"'<>?#]+/);
  if (doi) return doi[0];

  // Otherwise hand the full URL to grimoire, which scrapes citation meta tags
  // and falls back to treating it as a direct PDF.
  return rawUrl;
}

// What kind of identifier `resolveInput` produced, for the popup.
function describeInput(input) {
  if (/^[0-9]{4}\.[0-9]{4,5}$/.test(input)) return "arXiv";
  if (/^10\.\d{4,9}\//.test(input)) return "DOI";
  if (/^PMC\d+$/i.test(input)) return "PMCID";
  if (/^\d+$/.test(input)) return "PMID";
  return "URL";
}

const NOT_CONNECTED =
  "Could not reach Grimoire. Run `grimoire browser install`, then reload " +
  "this extension; `grimoire browser status` shows what is connected.";

// Send one request to the native host. Resolves to its reply, or throws an
// Error whose message says what to do.
async function ask(request) {
  let response;
  try {
    response = await api.runtime.sendNativeMessage(HOST, request);
  } catch (error) {
    throw new Error(NOT_CONNECTED + " (" + messageOf(error) + ")");
  }
  if (!response) throw new Error("Grimoire sent no reply.");
  if (response.ok !== true) {
    throw new Error("Grimoire error: " + (response.error || "unknown error"));
  }
  return response;
}

function messageOf(error) {
  return error && error.message ? error.message : String(error);
}

// Add one input, normalizing the reply into { ok, status, keys, message } for
// the popup and notifications.
async function sendToGrimoire(input, force = false) {
  let response;
  try {
    response = await ask({ action: "add", input, force });
  } catch (error) {
    return { ok: false, message: error.message };
  }
  const keys = Array.isArray(response.keys) ? response.keys : [];
  if (response.status === "skipped") {
    return {
      ok: true,
      status: "skipped",
      keys,
      message: "Already in your library (skipped).",
    };
  }
  return {
    ok: true,
    status: "added",
    keys,
    message: keys.length ? "Added: " + keys.join(", ") : "Added to Grimoire.",
  };
}

function notify(title, message) {
  try {
    api.notifications.create({
      type: "basic",
      iconUrl: api.runtime.getURL("icons/icon-128.png"),
      title,
      message,
    });
  } catch {
    // Notifications are best-effort; ignore if unavailable.
  }
}

async function addActiveTab() {
  const tabs = await api.tabs.query({ active: true, currentWindow: true });
  const tab = tabs && tabs[0];
  if (!tab || !tab.url) {
    notify("Grimoire", "No active tab URL to import.");
    return;
  }
  const result = await sendToGrimoire(resolveInput(tab.url));
  notify(result.ok ? "Grimoire" : "Grimoire — failed", result.message);
  if (result.ok) refreshBadge(tab.id, tab.url);
}

// --- ✓ on the toolbar icon for papers already in the library ---

const SAVED_COLOUR = "#c3e88d";
const SAVED_TEXT_COLOUR = "#222436";

// Only arXiv IDs and DOIs can be looked up without fetching anything, so
// other pages never start the host.
function lookupInput(url) {
  if (!/^https?:/i.test(url || "")) return null;
  const input = resolveInput(url);
  const kind = describeInput(input);
  return kind === "arXiv" || kind === "DOI" ? input : null;
}

async function refreshBadge(tabId, url) {
  const input = lookupInput(url);
  if (!input) {
    await setBadge(tabId, "", "Add to Grimoire");
    return;
  }
  let reply;
  try {
    reply = await ask({ action: "lookup", input });
  } catch {
    // Not set up yet: leave the icon plain. The popup explains the problem.
    await setBadge(tabId, "", "Add to Grimoire");
    return;
  }
  // The tab may have moved on while grimoire answered; don't mark the new
  // page with the old page's state.
  const tab = await api.tabs.get(tabId).catch(() => null);
  if (!tab || tab.url !== url) return;
  if (reply.found) {
    await setBadge(tabId, "✓", "In Grimoire: " + reply.found.title, true);
  } else {
    await setBadge(tabId, "", "Add to Grimoire");
  }
}

async function setBadge(tabId, text, title, saved = false) {
  try {
    await api.action.setBadgeText({ tabId, text });
    if (saved) {
      await api.action.setBadgeBackgroundColor({ tabId, color: SAVED_COLOUR });
      if (api.action.setBadgeTextColor) {
        await api.action.setBadgeTextColor({ tabId, color: SAVED_TEXT_COLOUR });
      }
    }
    await api.action.setTitle({ tabId, title });
  } catch {
    // The tab closed in the meantime.
  }
}

async function refreshVisibleTabs() {
  const tabs = await api.tabs.query({ active: true });
  await Promise.all(tabs.map((tab) => refreshBadge(tab.id, tab.url)));
}

api.runtime.onStartup.addListener(refreshVisibleTabs);

api.tabs.onActivated.addListener(async ({ tabId }) => {
  const tab = await api.tabs.get(tabId).catch(() => null);
  if (tab) refreshBadge(tab.id, tab.url);
});

api.tabs.onUpdated.addListener((tabId, change, tab) => {
  if (change.url || change.status === "complete") refreshBadge(tabId, tab.url);
});

// --- Address bar: `g`, a space, then words or #tags ---

const OMNIBOX_ROWS = 6;

// Chrome reads suggestion descriptions as XML with <match> and <dim>;
// Firefox shows them as plain text, tags and all.
const MARKUP = !String(globalThis.location && location.protocol).startsWith("moz-");

function escapeXml(text) {
  if (!MARKUP) return String(text);
  return String(text).replace(
    /[&<>"']/g,
    (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&apos;" })[c],
  );
}

function byline(hit) {
  const authors = hit.authors || [];
  const first = authors.length ? surname(authors[0]) : "";
  const who = authors.length > 1 ? first + " et al." : first;
  return [who, hit.year].filter(Boolean).join(" ");
}

function surname(name) {
  return name.includes(",") ? name.split(",")[0].trim() : name.trim().split(/\s+/).pop();
}

function describeHit(hit) {
  const title = escapeXml(hit.title || hit.key);
  const extra = [byline(hit), ...(hit.tags || []).map((t) => "#" + t)].filter(Boolean).join("  ");
  if (!extra) return title;
  return MARKUP ? title + "  <dim>" + escapeXml(extra) + "</dim>" : title + "  —  " + extra;
}

// What a picked row stands for: its web page, else its PDF.
function hitTarget(hit) {
  return hit.url || "grimoire-pdf:" + hit.key;
}

let omniboxSequence = 0;
let omniboxTop = null; // best match for what is typed right now

if (api.omnibox) {
  api.omnibox.setDefaultSuggestion({ description: "Search Grimoire" });

  api.omnibox.onInputStarted.addListener(() => {
    omniboxTop = null;
  });

  api.omnibox.onInputChanged.addListener(async (text, suggest) => {
    const sequence = ++omniboxSequence;
    let reply;
    try {
      reply = await ask({ action: "search", query: text, limit: OMNIBOX_ROWS });
    } catch (error) {
      if (sequence !== omniboxSequence) return;
      omniboxTop = null;
      api.omnibox.setDefaultSuggestion({ description: escapeXml(error.message) });
      suggest([]);
      return;
    }
    if (sequence !== omniboxSequence) return; // a newer keystroke won
    const [top, ...rest] = reply.results;
    omniboxTop = top || null;
    let description = "Search Grimoire";
    if (top) description = describeHit(top);
    else if (text.trim()) {
      const words = escapeXml(text.trim());
      description = "No papers match " + (MARKUP ? "<match>" + words + "</match>" : "“" + words + "”");
    }
    api.omnibox.setDefaultSuggestion({ description });
    suggest(rest.map((hit) => ({ content: hitTarget(hit), description: describeHit(hit) })));
  });

  api.omnibox.onInputEntered.addListener(async (text, disposition) => {
    let target = text;
    if (!/^(https?:|grimoire-pdf:)/.test(text)) {
      // The first row arrives as the typed words, meaning "the best match".
      target = omniboxTop ? hitTarget(omniboxTop) : null;
    }
    if (!target) {
      target = api.runtime.getURL("search.html?tab&q=" + encodeURIComponent(text));
    }
    if (target.startsWith("grimoire-pdf:")) {
      try {
        await ask({ action: "open_pdf", key: target.slice("grimoire-pdf:".length) });
      } catch (error) {
        notify("Grimoire — failed", error.message);
      }
      return;
    }
    if (disposition === "currentTab") {
      const [tab] = await api.tabs.query({ active: true, currentWindow: true });
      if (tab) {
        await api.tabs.update(tab.id, { url: target });
        return;
      }
    }
    await api.tabs.create({ url: target, active: disposition !== "newBackgroundTab" });
  });
}

// Toolbar keyboard shortcut.
api.commands.onCommand.addListener((command) => {
  if (command === "add-current-tab") addActiveTab();
});

// Right-click → "Add to Grimoire" on the page or a link.
api.runtime.onInstalled.addListener(() => {
  refreshVisibleTabs();
  api.contextMenus.create({
    id: "grimoire-add-page",
    title: "Add page to Grimoire",
    contexts: ["page"],
  });
  api.contextMenus.create({
    id: "grimoire-add-link",
    title: "Add link to Grimoire",
    contexts: ["link"],
  });
});

api.contextMenus.onClicked.addListener(async (info, tab) => {
  const target =
    info.menuItemId === "grimoire-add-link" ? info.linkUrl : (tab && tab.url);
  if (!target) return;
  const result = await sendToGrimoire(resolveInput(target));
  notify(result.ok ? "Grimoire" : "Grimoire — failed", result.message);
  if (result.ok && tab) refreshBadge(tab.id, tab.url);
});

// Requests the popup and search page may pass through to the host.
const PAGE_ACTIONS = new Set(["lookup", "search", "open_pdf", "update", "remove"]);

// Messages from the popup.
api.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (message && message.type === "resolve") {
    const input = resolveInput(message.url);
    sendResponse({ input, kind: describeInput(input) });
    return false;
  }
  if (message && message.type === "add") {
    sendToGrimoire(resolveInput(message.url), message.force === true).then(
      (result) => {
        if (result.ok && message.tabId !== undefined) {
          refreshBadge(message.tabId, message.url);
        }
        sendResponse(result);
      },
    );
    return true; // keep the channel open for the async reply
  }
  // Edits made just before the popup closed. The popup may be gone before
  // grimoire answers (Firefox removes it at once), so this script sends them.
  if (message && message.type === "save-edits" && message.request &&
      message.request.action === "update") {
    ask(message.request)
      .catch((error) => notify("Grimoire — edits not saved", error.message))
      .finally(() => {
        if (message.tabId !== undefined) refreshBadge(message.tabId, message.url);
      });
    return false;
  }
  // The popup changed or removed a paper; update the icon at once.
  if (message && message.type === "refresh-badge" && message.tabId !== undefined) {
    refreshBadge(message.tabId, message.url);
    return false;
  }
  if (message && message.type === "host" && message.request &&
      PAGE_ACTIONS.has(message.request.action)) {
    // Errors travel as { error } because a rejected promise loses its text
    // on the way back to the page.
    ask(message.request).then(sendResponse, (error) => sendResponse({ error: error.message }));
    return true;
  }
  return false;
});
