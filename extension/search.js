// Search the Grimoire library and open a paper: its arXiv or DOI page in the
// browser, or its PDF in the default PDF app. Runs as a popup-sized page
// (the Search link in the popup) and as an ordinary tab (search.html?tab&q=…
// from the address bar when nothing matched).
const api = (typeof browser !== "undefined") ? browser : chrome;

const $ = (id) => document.getElementById(id);
const LIMIT = 30;
const DEBOUNCE_MS = 80;

const state = {
  results: [],
  selected: 0,
  // Replies can arrive out of order; only the newest request may render.
  sequence: 0,
  timer: null,
};

const params = new URLSearchParams(location.search);
const asPopup = !params.has("tab");
if (!asPopup) document.body.classList.add("in-tab");

// In the popup, the Add/Edit | Search switch returns to the current tab's
// add (or edit) view. A tab opened from the address bar has no view to go
// back to, so it has no switch.
$("switch").hidden = !asPopup;
const from = params.get("from") === "edit" ? "Edit" : "Add";
$("back").textContent = from;
$("back").title = `Back to ${from === "Edit" ? "editing" : "adding"} this page (alt+←)`;
function back() {
  location.href = "popup.html";
}
$("back").addEventListener("click", (event) => {
  event.preventDefault();
  back();
});
document.addEventListener("keydown", (event) => {
  if (asPopup && event.altKey && event.key === "ArrowLeft") {
    event.preventDefault();
    back();
  }
});

const initial = params.get("q") || "";
$("query").value = initial;
$("query").focus();
search(initial);

$("query").addEventListener("input", () => {
  clearTimeout(state.timer);
  state.timer = setTimeout(() => search($("query").value), DEBOUNCE_MS);
});

$("query").addEventListener("keydown", (event) => {
  if (event.key === "ArrowDown" || (event.ctrlKey && event.key === "n")) {
    event.preventDefault();
    select(state.selected + 1);
  } else if (event.key === "ArrowUp" || (event.ctrlKey && event.key === "p")) {
    event.preventDefault();
    select(state.selected - 1);
  } else if (event.key === "Enter") {
    event.preventDefault();
    const hit = state.results[state.selected];
    if (!hit) return;
    if (event.shiftKey) openPdf(hit);
    else open(hit, event.metaKey || event.ctrlKey ? "new-tab" : "current");
  } else if (event.key === "Escape" && asPopup) {
    window.close();
  }
});

async function host(request) {
  const reply = await api.runtime.sendMessage({ type: "host", request });
  if (!reply || reply.error) throw new Error((reply && reply.error) || "No reply from Grimoire.");
  return reply;
}

async function search(query) {
  const sequence = ++state.sequence;
  let reply;
  try {
    reply = await host({ action: "search", query, limit: LIMIT });
  } catch (error) {
    if (sequence === state.sequence) showProblem(error.message);
    return;
  }
  if (sequence !== state.sequence) return;
  $("problem").hidden = true;
  state.results = reply.results;
  render(query, reply.total);
}

function render(query, total) {
  const shown = state.results.length;
  // An empty query lists the newest papers under a heading; a search shows
  // how many matched.
  $("list-label").hidden = Boolean(query.trim()) || shown === 0;
  $("count").textContent = !query.trim()
    ? ""
    : total > shown
      ? `${shown} of ${total}`
      : `${total}`;

  const empty = $("empty");
  empty.hidden = shown > 0;
  empty.textContent = query.trim() ? "No papers match." : "Your library is empty.";

  $("results").replaceChildren(...state.results.map(renderHit));
  select(0);
}

function renderHit(hit, index) {
  const item = document.createElement("li");
  item.role = "option";
  item.id = `hit-${index}`;
  item.title = hit.key;

  const title = document.createElement("div");
  title.className = "hit-title";
  title.textContent = hit.title || hit.key;

  const meta = document.createElement("div");
  meta.className = "hit-meta";
  const by = document.createElement("span");
  by.className = "hit-by";
  by.textContent = byline(hit);
  meta.append(by);
  if (hit.venue) {
    const venue = document.createElement("span");
    venue.textContent = hit.venue;
    meta.append(venue);
  }
  for (const tag of hit.tags) {
    const chip = document.createElement("button");
    chip.type = "button";
    chip.className = "hit-tag";
    chip.textContent = tag;
    chip.title = `Only papers tagged ${tag}`;
    chip.addEventListener("click", (event) => {
      event.stopPropagation();
      narrowToTag(tag);
    });
    meta.append(chip);
  }

  const actions = document.createElement("div");
  actions.className = "hit-actions";
  if (hit.url) {
    const page = document.createElement("button");
    page.type = "button";
    page.textContent = hit.arxiv ? "arXiv" : "DOI";
    page.title = hit.url;
    page.addEventListener("click", (event) => {
      event.stopPropagation();
      open(hit, event.metaKey || event.ctrlKey ? "new-tab" : "current");
    });
    actions.append(page);
  }
  if (hit.has_pdf) {
    const pdf = document.createElement("button");
    pdf.type = "button";
    pdf.textContent = "PDF";
    pdf.title = "Open the PDF in your PDF app";
    pdf.addEventListener("click", (event) => {
      event.stopPropagation();
      openPdf(hit);
    });
    actions.append(pdf);
  }

  const body = document.createElement("div");
  body.className = "hit-body";
  body.append(title, meta);
  item.append(body, actions);
  item.addEventListener("mousemove", () => {
    if (state.selected !== index) select(index);
  });
  item.addEventListener("click", (event) => {
    open(hit, event.metaKey || event.ctrlKey ? "new-tab" : "current");
  });
  item.addEventListener("auxclick", (event) => {
    if (event.button === 1) open(hit, "new-tab");
  });
  return item;
}

function byline(hit) {
  const authors = hit.authors || [];
  const first = authors.length ? surname(authors[0]) : "";
  const who = authors.length > 2 ? `${first} et al.` : authors.map(surname).join(" & ");
  return [who || first, hit.year].filter(Boolean).join(" · ");
}

function surname(name) {
  return name.includes(",") ? name.split(",")[0].trim() : name.trim().split(/\s+/).pop();
}

function narrowToTag(tag) {
  const query = $("query");
  const words = query.value.split(/\s+/).filter(Boolean);
  if (!words.includes(`#${tag}`)) words.push(`#${tag}`);
  query.value = `${words.join(" ")} `;
  query.focus();
  search(query.value);
}

function select(index) {
  const items = $("results").children;
  if (!items.length) {
    $("query").removeAttribute("aria-activedescendant");
    return;
  }
  state.selected = Math.max(0, Math.min(index, items.length - 1));
  for (const [i, item] of [...items].entries()) {
    item.classList.toggle("selected", i === state.selected);
    item.setAttribute("aria-selected", String(i === state.selected));
  }
  const current = items[state.selected];
  current.scrollIntoView({ block: "nearest" });
  $("query").setAttribute("aria-activedescendant", current.id);
}

/** Open the paper's web page in the current tab (replacing it) or a new one. */
async function open(hit, where) {
  if (!hit.url) {
    if (hit.has_pdf) return openPdf(hit);
    showProblem(`${hit.key} has no arXiv ID, DOI, or PDF to open.`);
    return;
  }
  if (where === "new-tab") {
    await api.tabs.create({ url: hit.url, active: false });
    return;
  }
  if (asPopup) {
    const [tab] = await api.tabs.query({ active: true, currentWindow: true });
    if (tab) await api.tabs.update(tab.id, { url: hit.url });
    else await api.tabs.create({ url: hit.url });
    window.close();
  } else {
    location.href = hit.url;
  }
}

async function openPdf(hit) {
  if (!hit.has_pdf) {
    showProblem(`${hit.key} has no PDF in the library.`);
    return;
  }
  try {
    await host({ action: "open_pdf", key: hit.key });
    if (asPopup) window.close();
  } catch (error) {
    showProblem(error.message);
  }
}

function showProblem(message) {
  const problem = $("problem");
  problem.hidden = false;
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
