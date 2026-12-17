// The popup: shows the tab, what Grimoire will import it as (an arXiv ID,
// DOI, PubMed ID, or the URL), whether the library already has it, and adds
// it on Add or Enter. Esc closes the popup without touching the library. The
// background script owns the native-messaging connection and the
// URL → identifier rules.
const api = (typeof browser !== "undefined") ? browser : chrome;

const $ = (id) => document.getElementById(id);

const state = { tabId: undefined, url: "", adding: false, done: false, found: null };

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

  const { input, kind } = await api.runtime.sendMessage({
    type: "resolve",
    url: tab.url,
  });
  $("title").textContent = tab.title || tab.url;
  $("title").title = tab.title || "";
  $("input-kind").textContent = kind;
  $("input-value").textContent = input;
  $("input-value").title = input;
  setStatus("Add to Grimoire");
  $("details").hidden = false;
  $("add").focus();

  // Only arXiv IDs and DOIs can be checked without fetching anything.
  if (kind === "arXiv" || kind === "DOI") {
    try {
      const reply = await host({ action: "lookup", input });
      if (reply.found && !state.adding && !state.done) showFound(reply.found);
    } catch {
      // Not connected: adding will explain the problem.
    }
  }
}

/** The library already has this paper. */
function showFound(hit) {
  state.found = hit;
  setStatus("Already in Grimoire", "ok");
  $("title").textContent = hit.title;
  $("title").title = hit.title;
  showKeys([hit.key]);
  $("open-pdf").hidden = !hit.has_pdf;
  $("hint").textContent = hit.has_pdf ? "" : "no PDF";
  $("add").textContent = "Done";
  state.done = true;
}

$("force").addEventListener("change", () => {
  // Ticking "import again" on a paper the library has turns Done back into Add.
  if (!state.found) return;
  state.done = !$("force").checked;
  $("add").textContent = state.done ? "Done" : "Add";
});

$("open-pdf").addEventListener("click", async () => {
  const key = state.found ? state.found.key : null;
  if (!key) return;
  try {
    await host({ action: "open_pdf", key });
    window.close();
  } catch (error) {
    showProblem(error.message);
  }
});

/** Ask the native host, via the background script. */
async function host(request) {
  const reply = await api.runtime.sendMessage({ type: "host", request });
  if (!reply || reply.error) throw new Error((reply && reply.error) || "No reply from Grimoire.");
  return reply;
}

function showKeys(keys) {
  $("keys").replaceChildren(
    ...keys.map((key) => {
      const li = document.createElement("li");
      li.textContent = key;
      li.title = key;
      return li;
    }),
  );
  $("added").hidden = keys.length === 0;
}

async function add() {
  if (state.done) {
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
  setStatus("Added to Grimoire", "ok");
  showKeys(result.keys || []);
  $("open-pdf").hidden = true;
  $("force").closest("label").hidden = true;
  $("hint").textContent = "";
  $("add").textContent = "Done";
  state.done = true;
}

$("add").addEventListener("click", add);
document.addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !$("details").hidden && event.target.tagName !== "BUTTON") {
    event.preventDefault();
    add();
  } else if (event.key === "Escape") {
    window.close();
  }
});

function setStatus(text, kind) {
  $("status").textContent = text;
  $("status").className = kind || "";
}

function fail(status, message) {
  setStatus(status, "bad");
  showProblem(message);
}

function showProblem(message) {
  const problem = $("problem");
  problem.hidden = false;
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
