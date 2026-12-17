// The popup. For a page not in Grimoire it shows what the tab imports as (an
// arXiv ID, DOI, PubMed ID, or the URL) and adds it on Add or Enter; Esc
// closes without touching the library. For a paper already in the library
// it edits the title and tags. The edits are saved when the popup closes:
// Done, Enter, Esc, or clicking away. The background script owns the
// native-messaging connection and the URL → identifier rules.
const api = (typeof browser !== "undefined") ? browser : chrome;

const $ = (id) => document.getElementById(id);

const state = {
  tabId: undefined,
  url: "",
  adding: false,
  added: false,
  // Editing a paper in the library:
  paper: null, // the reference as grimoire last returned it
  tags: [], // the tags shown
  allTags: [], // [{ name, count }] across the library
  removed: false,
  handedOff: false, // edits passed to the background script on close
  flushing: null,
};

main().catch((error) => fail("Something went wrong", messageOf(error)));

async function main() {
  const [tab] = await api.tabs.query({ active: true, currentWindow: true });
  if (!tab || !/^https?:/.test(tab.url || "")) {
    setStatus("Nothing to add", "bad");
    showProblem("Only web pages (http and https) can be added to Grimoire.");
    return;
  }
  state.tabId = tab.id;
  state.url = tab.url;

  const { input, kind } = await api.runtime.sendMessage({ type: "resolve", url: tab.url });
  $("title").textContent = tab.title || tab.url;
  $("title").title = tab.title || "";
  $("input-kind").textContent = kind;
  $("input-value").textContent = input;
  $("input-value").title = input;

  // Only arXiv IDs and DOIs can be checked without fetching anything.
  if (kind === "arXiv" || kind === "DOI") {
    try {
      const reply = await host({ action: "lookup", input, include_tags: true });
      if (reply.found) {
        showEditor(reply.found, reply.tags || [], "Already in Grimoire");
        return;
      }
    } catch {
      // Not connected: adding will explain the problem.
    }
  }
  setStatus("Add to Grimoire");
  $("details").hidden = false;
  $("add").focus();
}

// --- Adding ---

async function add() {
  if (state.added) {
    window.close();
    return;
  }
  if (state.adding || !state.url) return;
  state.adding = true;
  $("add").disabled = true;
  $("problem").hidden = true;
  setStatus("Adding…");
  $("hint").textContent = "fetching metadata and PDF";

  let result;
  try {
    result = await api.runtime.sendMessage({
      type: "add",
      tabId: state.tabId,
      url: state.url,
      force: $("force").checked,
    });
  } catch (error) {
    result = { ok: false, message: messageOf(error) };
  }
  state.adding = false;
  $("add").disabled = false;

  if (!result.ok) {
    setStatus("Not added", "bad");
    $("hint").textContent = "";
    showProblem(result.message);
    return;
  }
  if (result.status === "skipped") {
    setStatus("Already in Grimoire", "warn");
    $("hint").textContent = "same DOI or title";
    return; // leave "import again" available
  }
  const keys = result.keys || [];
  // One new paper: go straight to tagging it.
  if (keys.length === 1) {
    try {
      const reply = await host({ action: "lookup", key: keys[0], include_tags: true });
      $("details").hidden = true;
      showEditor(reply.found, reply.tags || [], "Added to Grimoire");
      return;
    } catch {
      // Fall through to the plain confirmation.
    }
  }
  setStatus("Added to Grimoire", "ok");
  $("keys").replaceChildren(
    ...keys.map((key) => {
      const li = document.createElement("li");
      li.textContent = key;
      li.title = key;
      return li;
    }),
  );
  $("added").hidden = keys.length === 0;
  $("force").closest("label").hidden = true;
  $("hint").textContent = "";
  $("add").textContent = "Done";
  state.added = true;
}

$("add").addEventListener("click", add);

document.addEventListener("keydown", (event) => {
  // Enter anywhere in the add view adds (a focused button handles its own).
  if (event.key === "Enter" && !$("details").hidden && event.target.tagName !== "BUTTON") {
    event.preventDefault();
    add();
  }
});

// --- Editing a paper in the library ---

function showEditor(paper, allTags, status) {
  state.paper = paper;
  state.tags = [...paper.tags];
  state.allTags = allTags;
  setStatus(status, "ok");
  $("mode").textContent = "Edit";
  $("details").hidden = true;
  $("editor").hidden = false;
  $("edit-title").value = paper.title;
  $("edit-key").textContent = paper.key;
  $("edit-key").title = "Library key";
  $("open-pdf").hidden = !paper.has_pdf;
  $("edit-hint").textContent = "saved on close";
  renderTags();
  $("tag-input").focus();
}

function renderTags() {
  $("tags").replaceChildren(
    ...state.tags.map((tag) => {
      const chip = document.createElement("span");
      chip.className = "tag";
      chip.textContent = tag;
      const remove = document.createElement("button");
      remove.type = "button";
      remove.title = `Remove ${tag}`;
      remove.setAttribute("aria-label", `Remove tag ${tag}`);
      remove.textContent = "×";
      remove.addEventListener("click", () => {
        state.tags = state.tags.filter((t) => t !== tag);
        renderTags();
        $("tag-input").focus();
      });
      chip.append(remove);
      return chip;
    }),
  );

  const unused = unusedTags();
  $("tag-options").replaceChildren(
    ...unused.map((t) => {
      const option = document.createElement("option");
      option.value = t.name;
      option.label = `${t.count}`;
      return option;
    }),
  );
  renderSuggestions(unused);
}

function hasTag(tag) {
  return state.tags.some((t) => t.toLowerCase() === tag.toLowerCase());
}

function unusedTags() {
  return state.allTags.filter((t) => !hasTag(t.name));
}

/** The most-used tags, as one-click buttons, narrowed by what is typed. */
function renderSuggestions(unused) {
  const typed = $("tag-input").value.trim().toLowerCase();
  const matches = unused
    .filter((t) => !typed || t.name.toLowerCase().includes(typed))
    .slice(0, 8);
  $("suggestions").replaceChildren(
    ...matches.map((t) => {
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = t.name;
      button.title = `${t.count} paper${t.count === 1 ? "" : "s"}`;
      button.addEventListener("click", () => addTag(t.name));
      return button;
    }),
  );
}

/**
 * Tags are kept as typed, like `grimoire update --add-tag`. An existing tag
 * that differs only in case is reused so the library keeps one spelling.
 */
function addTag(raw) {
  const typed = raw.trim().replace(/\s+/g, "-");
  const existing = state.allTags.find((t) => t.name.toLowerCase() === typed.toLowerCase());
  const tag = existing ? existing.name : typed;
  if (tag && !hasTag(tag)) state.tags.push(tag);
  $("tag-input").value = "";
  renderTags();
  $("tag-input").focus();
}

$("tag-input").addEventListener("keydown", (event) => {
  const input = event.target;
  if (event.key === "Enter" || event.key === "," || (event.key === "Tab" && input.value.trim())) {
    if (input.value.trim()) {
      event.preventDefault();
      addTag(input.value);
    } else if (event.key === "Enter") {
      event.preventDefault();
      finish();
    }
  } else if (event.key === "Backspace" && !input.value && state.tags.length) {
    state.tags.pop();
    renderTags();
  }
});

$("tag-input").addEventListener("input", () => renderSuggestions(unusedTags()));

$("edit-title").addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    finish();
  }
});

$("done").addEventListener("click", () => finish());

$("open-pdf").addEventListener("click", async () => {
  if (!(await flush())) return;
  try {
    await host({ action: "open_pdf", key: state.paper.key });
    window.close();
  } catch (error) {
    showProblem(error.message);
  }
});

$("remove").addEventListener("click", async () => {
  if (!state.paper) return;
  const button = $("remove");
  // Ask once more: the PDF and any notes go with it.
  if (!button.classList.contains("confirm")) {
    button.classList.add("confirm");
    button.textContent = "Really move to trash?";
    setTimeout(() => {
      button.classList.remove("confirm");
      button.textContent = "Move to trash";
    }, 4000);
    return;
  }
  try {
    const reply = await host({ action: "remove", key: state.paper.key });
    state.removed = true;
    setStatus("Moved to trash", "ok");
    $("editor").hidden = true;
    showProblem(`Restore it by moving \`${reply.trash_path}\` back into the library.`, "note");
    refreshBadge();
    setTimeout(() => window.close(), 2500);
  } catch (error) {
    showProblem(error.message);
  }
});

// Switch this popup to the search page, saving edits first. The search
// page's switch names this view ("Add" or "Edit") to come back to.
$("open-search").addEventListener("click", async (event) => {
  event.preventDefault();
  const from = $("mode").textContent === "Edit" ? "edit" : "add";
  if (await flush()) location.href = `search.html?from=${from}`;
});

document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  event.preventDefault();
  if (state.paper && !state.removed) finish();
  else window.close();
});

// Clicking outside the popup closes it without an event we can wait on, so
// pending edits go to the background script, which outlives the popup.
// Chrome reports "hidden"; Firefox, "pagehide".
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "hidden") saveOnClose();
});
window.addEventListener("pagehide", saveOnClose);

function saveOnClose() {
  // Done/Enter are already sending them and close the popup afterwards.
  if (state.flushing) return;
  const request = pendingUpdate();
  if (!request) return;
  state.handedOff = true; // the background script sends them; don't send twice
  api.runtime
    .sendMessage({ type: "save-edits", request, tabId: state.tabId, url: state.url })
    .catch(() => {});
}

async function finish() {
  if (await flush()) window.close();
}

/** Send title/tag edits, if any. Resolves to false if they failed. */
function flush() {
  if (state.flushing) return state.flushing;
  state.flushing = (async () => {
    const request = pendingUpdate();
    if (!request) return true;
    try {
      const reply = await host(request);
      state.paper = reply.found;
      state.tags = [...reply.found.tags];
      refreshBadge();
      return true;
    } catch (error) {
      setStatus("Edits not saved", "bad");
      showProblem(error.message);
      return false;
    } finally {
      state.flushing = null;
    }
  })();
  return state.flushing;
}

/**
 * The update for what changed since grimoire last answered, or null. Tags go
 * as additions and removals, so tags added elsewhere meanwhile are kept.
 */
function pendingUpdate() {
  const paper = state.paper;
  if (!paper || state.removed || state.handedOff) return null;
  const typed = $("tag-input").value.trim();
  if (typed) addTag(typed);
  const title = $("edit-title").value.replace(/\s+/g, " ").trim();
  const lower = (tags) => tags.map((t) => t.toLowerCase());
  const before = lower(paper.tags);
  const after = lower(state.tags);
  const add_tags = state.tags.filter((t) => !before.includes(t.toLowerCase()));
  const remove_tags = paper.tags.filter((t) => !after.includes(t.toLowerCase()));
  const newTitle = title && title !== paper.title ? title : undefined;
  if (!newTitle && !add_tags.length && !remove_tags.length) return null;
  return { action: "update", key: paper.key, title: newTitle, add_tags, remove_tags };
}

function refreshBadge() {
  api.runtime
    .sendMessage({ type: "refresh-badge", tabId: state.tabId, url: state.url })
    .catch(() => {});
}

// --- Shared ---

/** Ask the native host, via the background script. */
async function host(request) {
  const reply = await api.runtime.sendMessage({ type: "host", request });
  if (!reply || reply.error) throw new Error((reply && reply.error) || "No reply from Grimoire.");
  return reply;
}

function setStatus(text, kind) {
  $("status").textContent = text;
  $("status").className = kind || "";
}

function fail(status, message) {
  setStatus(status, "bad");
  showProblem(message);
}

function showProblem(message, kind) {
  const problem = $("problem");
  problem.hidden = false;
  problem.className = kind || "";
  // Show `commands` from grimoire's messages as code.
  problem.replaceChildren(
    ...String(message).split(/(`[^`]+`)/).map((part) => {
      if (part.length > 1 && part.startsWith("`") && part.endsWith("`")) {
        const code = document.createElement("code");
        code.textContent = part.slice(1, -1);
        return code;
      }
      return document.createTextNode(part);
    }),
  );
}

function messageOf(error) {
  return error && error.message ? error.message : String(error);
}
