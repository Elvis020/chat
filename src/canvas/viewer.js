// The canvas viewer: a board of artboards to pan and zoom around, each a
// screen in an iframe at its frame's size, with arrows for the linked flows.
// The app serves the board layout at `?board`.
(() => {
  const $ = (id) => document.getElementById(id);
  const stage = $("stage"), world = $("world"), flows = $("flows");
  const boardUrl = location.href.split(/[?#]/)[0] + "?board";
  const saved = "canvas-view:" + location.pathname;
  const MIN_ZOOM = 0.05, MAX_ZOOM = 4, PAD = 64, LABEL = 28;
  const SVG = "http://www.w3.org/2000/svg";

  let view = null;            // { x, y, z }: the board's offset and scale
  let board = null;           // what the app last served
  const boards = new Map();   // id → { el, iframe, data, links }
  let selected = null, live = null;
  let pinMode = false, pinCount = 0;
  const pinHighlight = document.createElement("div");
  pinHighlight.className = "pin-highlight";
  world.append(pinHighlight);

  // ── Where the board is ───────────────────────────────────────────────────
  const apply = () => {
    world.style.transform = `translate(${view.x}px, ${view.y}px) scale(${view.z})`;
    const dot = 24 * Math.max(view.z, 0.25);
    stage.style.backgroundSize = `${dot}px ${dot}px`;
    stage.style.backgroundPosition = `${view.x}px ${view.y}px`;
    $("zoom").textContent = Math.round(view.z * 100) + "%";
    // Labels stay readable at any zoom, as wide as their screen looks.
    for (const { el, data } of boards.values()) {
      const label = el.querySelector(".label");
      label.style.transform = `scale(${1 / view.z})`;
      label.style.width = data.frame.width * view.z + "px";
    }
    for (const badge of world.querySelectorAll(".pin-badge")) {
      badge.style.transform = `translate(-50%, -50%) scale(${1 / view.z})`;
    }
    try { sessionStorage.setItem(saved, JSON.stringify(view)); } catch (_) {}
    // Rings and arrowheads keep their size on screen at any zoom.
    if (board) redraw();
  };
  const bounds = () => {
    let left = Infinity, top = Infinity, right = -Infinity, bottom = -Infinity;
    for (const { data } of boards.values()) {
      left = Math.min(left, data.x);
      top = Math.min(top, data.y - LABEL);
      right = Math.max(right, data.x + data.frame.width);
      bottom = Math.max(bottom, data.y + data.frame.height);
    }
    return left === Infinity ? null : { left, top, width: right - left, height: bottom - top };
  };
  const fit = () => {
    const b = bounds(), area = stage.getBoundingClientRect();
    if (!b) { view = { x: area.width / 2, y: area.height / 2, z: 1 }; return apply(); }
    const z = Math.min((area.width - PAD * 2) / b.width, (area.height - PAD * 2) / b.height, 1);
    view = { z: Math.max(z, MIN_ZOOM), x: 0, y: 0 };
    view.x = (area.width - b.width * view.z) / 2 - b.left * view.z;
    view.y = (area.height - b.height * view.z) / 2 - b.top * view.z;
    apply();
  };
  const zoomAt = (factor, cx, cy) => {
    const z = Math.min(MAX_ZOOM, Math.max(MIN_ZOOM, view.z * factor));
    view.x = cx - (cx - view.x) * (z / view.z);
    view.y = cy - (cy - view.y) * (z / view.z);
    view.z = z;
    apply();
  };
  const zoomCentre = (factor) => {
    const area = stage.getBoundingClientRect();
    zoomAt(factor, area.width / 2, area.height / 2);
  };

  // Trackpad: two fingers pan, a pinch (or ⌘ and the wheel) zooms at the pointer.
  stage.addEventListener("wheel", (e) => {
    e.preventDefault();
    const area = stage.getBoundingClientRect();
    if (e.ctrlKey || e.metaKey) {
      zoomAt(Math.exp(-e.deltaY * 0.01), e.clientX - area.left, e.clientY - area.top);
    } else {
      view.x -= e.deltaX;
      view.y -= e.deltaY;
      apply();
    }
  }, { passive: false });

  // Dragging the empty board moves it.
  let drag = null;
  stage.addEventListener("pointerdown", (e) => {
    if (e.button !== 0 && e.button !== 1) return;
    const onBoard = e.target.closest(".artboard");
    if (onBoard && e.button === 0) return;
    if (!onBoard) { select(null); leave(); }
    drag = { x: e.clientX, y: e.clientY, vx: view.x, vy: view.y };
    stage.setPointerCapture(e.pointerId);
    stage.classList.add("panning");
  });
  stage.addEventListener("pointermove", (e) => {
    if (!drag) return;
    view.x = drag.vx + e.clientX - drag.x;
    view.y = drag.vy + e.clientY - drag.y;
    apply();
  });
  const endDrag = () => { drag = null; stage.classList.remove("panning"); };
  stage.addEventListener("pointerup", endDrag);
  stage.addEventListener("pointercancel", endDrag);

  $("zoom-in").onclick = () => zoomCentre(1.25);
  $("zoom-out").onclick = () => zoomCentre(0.8);
  $("zoom").onclick = () => zoomCentre(1 / view.z);
  $("fit").onclick = fit;
  $("refresh").onclick = () => location.reload();
  const setPinMode = (on) => {
    pinMode = !!on;
    $("pin-toggle").classList.toggle("on", pinMode);
    stage.classList.toggle("pinning", pinMode);
    if (pinMode) leave();
    else pinHighlight.style.display = "none";
  };
  $("pin-toggle").onclick = () => setPinMode(!pinMode);
  $("flows-toggle").onclick = () => {
    flows.classList.toggle("off");
    $("flows-toggle").classList.toggle("on", !flows.classList.contains("off"));
  };
  $("problems").onclick = () => {
    const list = $("problem-list");
    list.style.display = list.style.display === "block" ? "none" : "block";
  };

  // ── Picking and using artboards ──────────────────────────────────────────
  const select = (id) => {
    selected = id;
    for (const [key, { el }] of boards) el.classList.toggle("selected", key === id);
  };

  // Using a screen: its own clicks and scrolling, until Done or Escape.
  const enter = (id) => {
    leave();
    const entry = boards.get(id);
    if (!entry) return;
    live = id;
    entry.el.classList.add("live");
    $("hint-text").textContent = `Using ${entry.data.name}`;
    $("hint").style.display = "flex";
  };
  const leave = () => {
    if (!live) return;
    boards.get(live)?.el.classList.remove("live");
    live = null;
    $("hint").style.display = "none";
  };
  $("done").onclick = leave;
  const selectorOf = (el) => {
    if (!el || !el.tagName) return "el";
    const tag = el.tagName.toLowerCase();
    if (el.id) return `${tag}#${el.id}`;
    const classes = [...(el.classList || [])].filter((c) => c && !c.startsWith("__chat")).slice(0, 2);
    if (classes.length) return `${tag}.${classes.join(".")}`;
    const parent = el.parentElement;
    if (parent) {
      const same = [...parent.children].filter((c) => c.tagName === el.tagName);
      if (same.length > 1) return `${tag}:nth-of-type(${same.indexOf(el) + 1})`;
    }
    return tag;
  };
  const pinTargetAt = (clientX, clientY) => {
    const hit = document.elementsFromPoint(clientX, clientY).find((node) => node.classList?.contains("artboard"));
    if (!hit) return null;
    const entry = boards.get(hit.dataset.id);
    if (!entry || !entry.data.exists) return null;
    let doc;
    try { doc = entry.iframe.contentDocument; } catch (_) { return null; }
    if (!doc) return null;
    const frameRect = entry.iframe.getBoundingClientRect();
    const ix = (clientX - frameRect.left) / view.z;
    const iy = (clientY - frameRect.top) / view.z;
    if (ix < 0 || iy < 0 || ix > entry.data.frame.width || iy > entry.data.frame.height) return null;
    const target = doc.elementFromPoint(ix, iy);
    if (!target) return null;
    const r = target.getBoundingClientRect();
    if (r.width === 0 && r.height === 0) return null;
    return { entry, target, rect: r };
  };
  stage.addEventListener("pointermove", (e) => {
    if (!pinMode || drag) return;
    const hit = pinTargetAt(e.clientX, e.clientY);
    if (!hit) { pinHighlight.style.display = "none"; return; }
    const { entry, rect } = hit;
    const unit = 1 / Math.max(view.z, 0.05);
    Object.assign(pinHighlight.style, {
      display: "block",
      left: entry.data.x + rect.left + "px",
      top: entry.data.y + rect.top + "px",
      width: rect.width + "px",
      height: rect.height + "px",
      borderWidth: 1.5 * unit + "px",
    });
  });
  stage.addEventListener("pointerleave", () => { pinHighlight.style.display = "none"; });

  addEventListener("keydown", (e) => {
    if (e.key === "Escape") {
      if (playing()) stop();
      if (pinMode) setPinMode(false);
      leave();
      $("problem-list").style.display = "none";
    }
  });

  // ── Flows: arrows from the elements that link to where they go ──────────
  // Screens link as ordinary pages do: the artboard a URL is the page of.
  const bare = (url) => url.split(/[?#]/)[0];
  const boardAt = (url) => {
    const page = bare(url);
    for (const [id, { data }] of boards) if (data.exists && bare(data.url) === page) return id;
    return null;
  };
  const targetOf = (el, doc) => {
    try { return boardAt(new URL(el.getAttribute("href"), doc.baseURI).href); } catch (_) { return null; }
  };
  const readLinks = (id) => {
    const entry = boards.get(id);
    if (!entry) return;
    entry.links = [];
    let doc;
    try { doc = entry.iframe.contentDocument; } catch (_) { return; }
    if (!doc) return;
    const height = entry.data.frame.height, width = entry.data.frame.width;
    for (const el of doc.querySelectorAll("a[href], area[href]")) {
      const to = targetOf(el, doc);
      if (!to || to === id || !boards.has(to)) continue;
      const r = el.getBoundingClientRect();
      // Scrolled out of the screen: no arrow from it.
      if (r.bottom < 0 || r.top > height || r.right < 0 || r.left > width || (r.width === 0 && r.height === 0)) continue;
      entry.links.push({ to, rect: { x: r.left, y: r.top, width: r.width, height: r.height } });
    }
  };
  const svg = (tag, attrs) => {
    const el = document.createElementNS(SVG, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    return el;
  };
  // Connections as a prototyping tool draws them: a ring on the element that
  // links, a smooth curve, and an open arrowhead at the middle of the target
  // screen's near edge — its left edge going forward, its right edge going back.
  const drawFlows = () => {
    // Where linking elements are right now: screens settle, scroll and change.
    for (const id of boards.keys()) readLinks(id);
    flows.replaceChildren();
    const area = bounds();
    if (!area) return;
    // One screen pixel, in board units: rings, heads and lines keep their size.
    const unit = 1 / Math.max(view.z, 0.05);
    const padding = 12 * unit;
    const left = area.left - padding;
    const top = area.top - padding;
    const width = area.width + padding * 2;
    const height = area.height + padding * 2;
    Object.assign(flows.style, {
      left: left + "px", top: top + "px", width: width + "px", height: height + "px",
    });
    flows.setAttribute("viewBox", `${left} ${top} ${width} ${height}`);
    for (const { data, links } of boards.values()) {
      for (const link of links || []) {
        const target = boards.get(link.to)?.data;
        if (!target) continue;
        const r = link.rect;
        const head = 6 * unit, gap = 5 * unit;
        // Stacked more than side by side: out of the element's bottom or top,
        // into the middle of the target's top or bottom edge.
        const across = Math.max(target.x - (data.x + data.frame.width), data.x - (target.x + target.frame.width));
        const down = Math.max(target.y - (data.y + data.frame.height), data.y - (target.y + target.frame.height));
        let sx, sy, d, chevron;
        if (down > across) {
          const dir = target.y > data.y ? 1 : -1;
          sx = data.x + r.x + r.width / 2;
          sy = data.y + r.y + (dir > 0 ? r.height : 0);
          // Down a little right of the middle, up a little left: a pair that links
          // both ways reads as two lines.
          const ex = target.x + target.frame.width / 2 + dir * 24;
          const ey = (dir > 0 ? target.y : target.y + target.frame.height) - dir * gap;
          const bend = Math.max(80, Math.abs(ey - sy) * 0.45);
          d = `M ${sx} ${sy} C ${sx} ${sy + dir * bend}, ${ex} ${ey - dir * bend}, ${ex} ${ey}`;
          chevron = `M ${ex - head * 0.75} ${ey - dir * head} L ${ex} ${ey} L ${ex + head * 0.75} ${ey - dir * head}`;
        } else {
          // Side by side: into the middle of its left edge going forward, its right edge going back.
          const dir = target.x >= data.x + data.frame.width / 2 ? 1 : -1;
          sx = data.x + r.x + (dir > 0 ? r.width : 0);
          sy = data.y + r.y + r.height / 2;
          const ex = (dir > 0 ? target.x : target.x + target.frame.width) - dir * gap;
          const ey = target.y + target.frame.height / 2;
          const bend = Math.max(80, Math.abs(ex - sx) * 0.45);
          d = `M ${sx} ${sy} C ${sx + dir * bend} ${sy}, ${ex - dir * bend} ${ey}, ${ex} ${ey}`;
          chevron = `M ${ex - dir * head} ${ey - head * 0.75} L ${ex} ${ey} L ${ex - dir * head} ${ey + head * 0.75}`;
        }
        flows.append(
          svg("rect", { class: "source", x: data.x + r.x - 2 * unit, y: data.y + r.y - 2 * unit, "stroke-width": 1.5 * unit,
            width: r.width + 4 * unit, height: r.height + 4 * unit, rx: Math.min(r.height / 2, 10) + 2 * unit }),
          svg("path", { d, "stroke-width": 2 * unit }),
          svg("path", { d: chevron, "stroke-width": 2 * unit }),
          svg("circle", { class: "ring", cx: sx, cy: sy, r: 5 * unit, "stroke-width": 2 * unit }),
        );
      }
    }
  };
  // At most once a frame, however many things ask.
  let drawing = false;
  const redraw = () => {
    if (drawing) return;
    drawing = true;
    requestAnimationFrame(() => { drawing = false; drawFlows(); });
  };

  // ── Artboards from the board the app serves ─────────────────────────────
  const make = (data) => {
    const el = document.createElement("div");
    el.className = "artboard";
    el.innerHTML = `<div class="label"><span class="name"></span><span class="start"></span></div><div class="screen"></div>`;
    const iframe = document.createElement("iframe");
    iframe.addEventListener("load", () => {
      redraw();
      // Arrows follow the screen as it settles and changes: styles and fonts
      // arriving, content changing size or rewritten by its own scripts,
      // scrolling. Styles the app serves can land after `load`, so look again
      // a few times too.
      try {
        const win = iframe.contentWindow, doc = iframe.contentDocument;
        win.addEventListener("scroll", redraw, { passive: true });
        win.addEventListener("resize", redraw);
        doc.fonts?.ready.then(redraw);
        for (const sheet of doc.querySelectorAll("link[rel=stylesheet]")) sheet.addEventListener("load", redraw);
        new win.ResizeObserver(redraw).observe(doc.body || doc.documentElement);
        new win.MutationObserver(redraw).observe(doc.documentElement, { subtree: true, childList: true, attributes: true });
        for (const wait of [100, 300, 800, 2000]) setTimeout(redraw, wait);
      } catch (_) {}
    });
    el.querySelector(".screen").append(iframe);
    el.addEventListener("pointerdown", (e) => {
      if (pinMode && e.button === 0) {
        e.stopPropagation();
        e.preventDefault();
        const hit = pinTargetAt(e.clientX, e.clientY);
        if (!hit) return;
        const { entry, target, rect } = hit;
        pinCount += 1;
        const badge = document.createElement("div");
        badge.className = "pin-badge";
        badge.textContent = String(pinCount);
        Object.assign(badge.style, {
          left: entry.data.x + rect.left + rect.width + "px",
          top: entry.data.y + rect.top + "px",
          transform: `translate(-50%, -50%) scale(${1 / view.z})`,
        });
        world.append(badge);
        const text = (target.innerText || target.getAttribute("aria-label") || target.getAttribute("placeholder") || "").trim().replace(/\s+/g, " ").slice(0, 80);
        const payload = {
          type: "pin",
          selector: selectorOf(target),
          tag: target.tagName.toLowerCase(),
          text,
          rect: { x: Math.round(rect.left), y: Math.round(rect.top), w: Math.round(rect.width), h: Math.round(rect.height) },
        };
        try { window.ipc?.postMessage(JSON.stringify(payload)); } catch (_) {}
        return;
      }
      if (live !== el.dataset.id) select(el.dataset.id);
      e.stopPropagation();
    });
    el.addEventListener("dblclick", () => { if (!pinMode) enter(el.dataset.id); });
    world.append(el);
    return { el, iframe, data, links: [] };
  };
  const place = (entry, data) => {
    const { el, iframe } = entry;
    el.dataset.id = data.id;
    Object.assign(el.style, { left: data.x + "px", top: data.y + "px", width: data.frame.width + "px", height: data.frame.height + "px" });
    el.querySelector(".name").textContent = data.name;
    el.querySelector(".start").textContent = board.start === data.id ? "Start" : "";
    const screen = el.querySelector(".screen");
    screen.querySelector(".missing")?.remove();
    if (!data.exists) {
      const missing = document.createElement("div");
      missing.className = "missing";
      missing.textContent = `${data.file} doesn't exist yet.`;
      screen.append(missing);
    }
    // Again once its file appears, not only when it moves.
    const src = data.exists ? data.url : "about:blank";
    if (iframe.dataset.src !== src) {
      iframe.dataset.src = src;
      iframe.src = src;
    }
    entry.data = data;
  };
  const render = () => {
    document.title = board.name;
    $("title").textContent = board.name;
    const seen = new Set();
    for (const data of board.artboards) {
      seen.add(data.id);
      place(boards.get(data.id) || (boards.set(data.id, make(data)), boards.get(data.id)), data);
    }
    for (const [id, { el }] of boards) {
      if (!seen.has(id)) { el.remove(); boards.delete(id); }
    }
    if (live && !boards.has(live)) leave();
    if (selected && !boards.has(selected)) select(null);
    $("empty").style.display = boards.size ? "none" : "flex";
    const problems = board.problems || [];
    $("problems").style.display = problems.length ? "inline-flex" : "none";
    $("problems").textContent = problems.length === 1 ? "1 problem" : `${problems.length} problems`;
    $("problem-list").replaceChildren(...problems.map((p) => Object.assign(document.createElement("div"), { textContent: p })));
    if (!problems.length) $("problem-list").style.display = "none";
    redraw();
  };
  const load = async () => {
    try {
      board = await (await fetch(boardUrl, { cache: "no-store" })).json();
    } catch (e) {
      board = { name: "Canvas", artboards: [], problems: [`Couldn't read the canvas: ${e}`] };
    }
    render();
    if (!view) fit(); else apply();
  };

  // ── Playing the prototype: one screen at a time, following its links ────
  const player = $("play-screen");
  let trail = [], stepping = false;
  const playing = () => $("play").style.display === "flex";
  // The frame at the screen's size, scaled down only to fit.
  const fitPlay = (frame) => {
    const area = $("play-stage").getBoundingClientRect();
    const scale = Math.min(1, (area.width - 48) / frame.width, (area.height - 48) / frame.height);
    Object.assign($("play-box").style, { width: frame.width * scale + "px", height: frame.height * scale + "px" });
    Object.assign($("play-frame").style, { width: frame.width + "px", height: frame.height + "px", transform: `scale(${scale})` });
  };
  const show = (id) => {
    const data = boards.get(id)?.data;
    if (!data) return;
    $("play-title").textContent = data.name;
    $("play-back").disabled = trail.length < 2;
    fitPlay(data.frame);
  };
  const goTo = (id) => {
    const data = boards.get(id)?.data;
    if (!data) return;
    stepping = true;
    player.src = data.url;
    show(id);
  };
  const play = () => {
    if (!board || !boards.size) return;
    leave();
    const start = (selected && boards.has(selected) && selected) || (board.start && boards.has(board.start) && board.start) || boards.keys().next().value;
    trail = [start];
    $("play").style.display = "flex";
    goTo(start);
  };
  const stop = () => {
    $("play").style.display = "none";
    player.src = "about:blank";
  };
  // Clicking what isn't a link shows where the links are.
  const hotspots = (doc) => {
    const links = [...doc.querySelectorAll("a[href], area[href]")].filter((el) => targetOf(el, doc));
    for (const el of links) {
      el.style.setProperty("outline", "2px solid rgb(37 99 235 / 0.55)", "important");
      el.style.setProperty("outline-offset", "2px", "important");
    }
    setTimeout(() => links.forEach((el) => { el.style.removeProperty("outline"); el.style.removeProperty("outline-offset"); }), 450);
  };
  player.addEventListener("load", () => {
    let url;
    try { url = player.contentWindow.location.href; } catch (_) { return; }
    if (url === "about:blank") return;
    const id = boardAt(url);
    // Followed a link, rather than Back or Restart: a step forward.
    if (id && !stepping && trail[trail.length - 1] !== id) trail.push(id);
    stepping = false;
    if (id) show(id);
    else $("play-title").textContent = player.contentDocument?.title || url;
    try {
      const doc = player.contentDocument;
      doc.addEventListener("click", (e) => { if (!e.target.closest("a[href], area[href], button, input, select, textarea, label")) hotspots(doc); });
    } catch (_) {}
  });
  $("play-button").onclick = play;
  $("play-close").onclick = stop;
  $("play-restart").onclick = () => { trail = trail.slice(0, 1); goTo(trail[0]); };
  $("play-back").onclick = () => {
    if (trail.length < 2) return;
    trail.pop();
    goTo(trail[trail.length - 1]);
  };
  addEventListener("resize", () => { if (playing()) show(trail[trail.length - 1]); });

  try { view = JSON.parse(sessionStorage.getItem(saved) || "null"); } catch (_) {}
  load();
})();
