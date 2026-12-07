"use strict";

(() => {
  const main = document.getElementById("studio-main");
  const video = document.getElementById("video-view");
  const speech = document.getElementById("speech-view");
  const speechCard = document.getElementById("speech-card");
  const panels = document.getElementById("studio-panels");
  const loading = document.getElementById("studio-loading");
  const error = document.getElementById("studio-panel-error");
  const links = document.querySelectorAll("[data-studio-tool]");
  const menu = document.querySelector(".studio-mobile-menu");
  const tools = new Map(Array.from(links, link => [link.dataset.studioTool, link.textContent.trim()]));
  const oldRoutes = new Map([
    ["/workspace", "writing"], ["/agent", "agent"], ["/schedules", "schedule"],
    ["/extensions", "extensions"], ["/settings", "settings"],
  ]);
  const views = new Map([["video", video], ["speech", speech]]);
  const frames = new Map();
  let active = "video";

  function selectUrl(url) {
    const key = oldRoutes.get(url.pathname) || url.searchParams.get("tool");
    if (tools.has(key)) return key;
    return url.hash === "#speech-card" ? "speech" : "video";
  }

  function measure(entry) {
    const height = Math.ceil(entry.main.getBoundingClientRect().height);
    if (height > 0) entry.frame.height = String(height);
  }

  function showPanel(entry, url) {
    loading.hidden = entry.status !== "loading";
    error.hidden = entry.status !== "error";
    entry.frame.hidden = entry.status !== "ready";
    if (entry.status !== "ready") return;
    if (active === "extensions") {
      entry.main.ownerDocument.dispatchEvent(new CustomEvent("studio:memory-context", {
        detail: { project: url.searchParams.get("project"), thread: url.searchParams.get("thread") },
      }));
    }
    measure(entry);
    if (url.hash) entry.main.ownerDocument.getElementById(url.hash.slice(1))?.scrollIntoView({ block: "start" });
  }

  function panelFor(key) {
    if (frames.has(key)) return frames.get(key);
    const frame = document.createElement("iframe");
    frame.title = tools.get(key);
    frame.className = "studio-panel";
    frame.height = "480";
    frame.hidden = true;
    frame.src = "/_studio/" + key;
    const entry = { frame, status: "loading", observer: null, main: null };
    frame.addEventListener("load", () => {
      entry.observer?.disconnect();
      const doc = frame.contentDocument;
      entry.main = doc?.getElementById("studio-main");
      entry.status = entry.main ? "ready" : "error";
      if (entry.main) {
        doc.addEventListener("click", routeClick);
        entry.observer = new ResizeObserver(() => measure(entry));
        entry.observer.observe(entry.main);
      }
      if (active === key) showPanel(entry, new URL(location.href));
    });
    frames.set(key, entry);
    panels.append(frame);
    return entry;
  }

  function display(url) {
    const next = selectUrl(url);
    if (active !== next) {
      for (const player of views.get(active)?.querySelectorAll("video, audio") || []) player.pause();
    }
    active = next;
    video.hidden = active !== "video";
    speech.hidden = active !== "speech";
    panels.hidden = views.has(active);
    if (active === "speech" && speechCard.hidden) {
      speechCard.hidden = false;
      speechCard.open = true;
    }
    for (const link of links) {
      if (link.dataset.studioTool === active) link.setAttribute("aria-current", "page");
      else link.removeAttribute("aria-current");
    }
    for (const [key, entry] of frames) {
      if (key !== active) entry.frame.hidden = true;
    }
    if (!panels.hidden) showPanel(panelFor(active), url);
    document.title = tools.get(active) + " · OpenCreator Studio";
  }

  function navigate(key, destination) {
    const url = new URL("/", location.origin);
    if (key !== "video") url.searchParams.set("tool", key);
    if (destination) {
      for (const [name, value] of destination.searchParams) {
        if (name !== "tool") url.searchParams.append(name, value);
      }
      url.hash = destination.hash;
    }
    if (url.href !== location.href) history.pushState(null, "", url);
    if (menu) menu.open = false;
    main.focus({ preventScroll: true });
    window.scrollTo(0, 0);
    display(url);
    openLinkedJob(url);
  }

  function openLinkedJob(url) {
    const job = url.searchParams.get("job");
    if (active === "video" && job) window.dispatchEvent(new CustomEvent("studio:open-job", { detail: job }));
  }

  function routeClick(event) {
    const target = event.target.closest("a[href]");
    if (!target || event.defaultPrevented || event.button || event.metaKey || event.ctrlKey
        || event.shiftKey || event.altKey || target.target || target.hasAttribute("download")) return;
    const url = new URL(target.href);
    if (url.origin !== location.origin) return;
    if (target.classList.contains("skip-to-content")) {
      event.preventDefault();
      main.focus();
      return;
    }
    const key = target.dataset.studioTool || oldRoutes.get(url.pathname)
      || (url.pathname === "/" ? url.searchParams.get("tool")
        || (url.hash === "#speech-card" ? "speech" : null)
        || (url.searchParams.has("job") || target.classList.contains("studio-brand") ? "video" : null) : null);
    if (!tools.has(key)) return;
    event.preventDefault();
    navigate(key, target.dataset.studioTool ? null : url);
  }

  document.getElementById("studio-panel-retry").addEventListener("click", () => {
    frames.get(active).frame.remove();
    frames.delete(active);
    main.focus({ preventScroll: true });
    display(new URL(location.href));
  });
  document.addEventListener("click", routeClick);
  window.addEventListener("popstate", () => {
    const url = new URL(location.href);
    display(url);
    openLinkedJob(url);
  });
  menu?.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && menu.open) {
      menu.open = false;
      menu.querySelector("summary").focus();
    }
  });
  display(new URL(location.href));
})();
