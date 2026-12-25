// Draws what the program says (src/page.rs) and tells it what is pressed. Every word and every decision is there;
// here is only how it looks and moves.
(() => {
  "use strict";
  const root = document.documentElement;
  const at = (id) => document.getElementById(id);

  // ---- small building blocks

  /** el("button.btn", {onclick, "aria-label": "..."}, "Copy", otherElement) */
  const el = (what, props, ...kids) => {
    const [tag, ...classes] = what.split(".");
    const node = document.createElement(tag);
    if (classes.length) node.className = classes.join(" ");
    if (tag === "button") node.type = "button";
    for (const [key, value] of Object.entries(props || {})) {
      if (value === undefined || value === null || value === false) continue;
      if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
      else node.setAttribute(key, value === true ? "" : value);
    }
    node.append(...kids.flat().filter((k) => k !== null && k !== undefined && k !== false && k !== ""));
    return node;
  };

  /** Makes what is in a node anew when it is something else than the last time. Says whether it was. */
  const fill = (node, what, make) => {
    const key = JSON.stringify(what);
    if (node.key === key) return false;
    node.key = key;
    node.replaceChildren(...[make()].flat().filter(Boolean));
    return true;
  };

  /** The same line by line: what did not change stays where it is, with the pointer on it. */
  const fillRows = (host, rows, make) => {
    const old = new Map([...host.children].map((node) => [node.dataset.id, node]));
    const nodes = rows.map((row) => {
      const key = JSON.stringify(row);
      const there = old.get(row.id);
      if (there && there.key === key) return there;
      const node = make(row);
      node.dataset.id = row.id;
      node.key = key;
      if (there && there.contains(document.activeElement)) {
        const place = [...there.querySelectorAll("button")].indexOf(document.activeElement);
        queueMicrotask(() => node.querySelectorAll("button")[place]?.focus({ preventScroll: true }));
      }
      return node;
    });
    const same = nodes.length === host.children.length && nodes.every((n, i) => n === host.children[i]);
    if (!same) host.replaceChildren(...nodes);
  };

  // Our own line drawings, those of the app: straight lines and sharp corners only.
  const shapes = {
    tick: "M3.500 12.500l5.500 5.500L20.500 6.500",
    cross: "M5.500 5.500l13 13M18.500 5.500l-13 13",
    back: "M15.500 4.500L8 12l7.500 7.500",
    warn: "M12 4L3 20h18zM12 10v4.500M12 16v2",
    phone: "M7 2.500h10v19H7zM10.500 5.500h3",
    drive: "M3 7.500h13v9H3zM16 10h5v4h-5M6 12h4",
    folder: "M3 19V5.500h6l2.200 2.600H21V19z",
    pad: "M6.500 7h11l3 3 1.500 8.500h-4L14.500 15h-5L6 18.500H2L3.500 10zM8 9v4M6 11h4M14.500 10h2M16.500 12.500h2",
    files: "M7 3h7l5 5v10H7zM14 3v5h5M4 7v14h11",
    play: "M4 4.500h16v15H4zM10 8.500v7l5.500-3.500z",
    brush: "M4 20l1.500-5.500L16 4l4 4L9.500 18.500z",
  };
  const icon = (name, more = "") => {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("class", `icon ${more}`.trim());
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
    path.setAttribute("d", shapes[name] || "");
    svg.append(path);
    return svg;
  };

  // How far the ink of a capital starts behind its box, in parts of the letter's size (Antonio 700, read from the
  // font). A headline starts on the line of the words below it.
  const starts = { A: 0.014, C: 0.06, G: 0.06, J: 0.041, O: 0.06, Q: 0.06, S: 0.04, T: 0.009, V: 0.019, W: 0.023, X: 0.02, Y: 0.008, Z: 0.031 };
  const headline = (kind, text) => {
    const node = el(kind, {}, text);
    node.style.marginLeft = `${-(starts[text[0]?.toUpperCase()] ?? 0.0645)}em`;
    return node;
  };

  // ---- to the program and back

  let toastEnds = 0;
  const toast = (text) => {
    at("toast").textContent = text;
    at("toast").classList.add("on");
    clearTimeout(toastEnds);
    toastEnds = setTimeout(() => at("toast").classList.remove("on"), Math.max(2600, text.length * 65));
  };

  const tell = async (act) => {
    try {
      const answer = await fetch("do", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(act) });
      const said = await answer.json();
      if (!said.ok) toast(said.text);
      else if (said.answer?.text) await copy(said.answer.text);
    } catch {
      // The program is not there any more: the page says so by itself in a moment.
    }
  };

  const copy = async (text) => {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const field = el("textarea", { readonly: true });
      field.value = text;
      document.body.append(field);
      field.select();
      document.execCommand("copy");
      field.remove();
    }
    toast("The details are copied. Paste them into a message.");
  };

  // The second half of a double press belongs to what was there before it. So the buttons of a page that has just come
  // are dead for a moment, those of a question for longer, and nothing is pressed twice in a row.
  let deadUntil = 0;
  let last = { what: "", when: -1e9 };
  const rest = (time) => { deadUntil = Math.max(deadUntil, performance.now() + time); };
  const press = (act) => {
    const [now, what] = [performance.now(), JSON.stringify(act)];
    if (now < deadUntil || (what === last.what && now - last.when < 400)) return;
    last = { what, when: now };
    tell(act);
  };

  const button = (b, kind) => el(`button.${kind}`, { onclick: () => press(b.act), disabled: b.off }, b.title);
  const buttons = (main, others) =>
    (main || others.length) && el("div.buttons", {}, main && button(main, "btn.main"), others.map((b) => button(b, "btn")));

  // ---- a line of a list

  /** A path that is longer than its line loses folders from its middle: the drive and the end say the most. */
  const shorter = (path, fits) => {
    if (fits(path)) return path;
    const [root, ...inner] = path.split("\\");
    for (let from = 1; from < inner.length; from += 1) {
      const text = [root, "\u2026", ...inner.slice(from)].join("\\");
      if (fits(text)) return text;
    }
    return path; // One name longer than the line: the style cuts its end.
  };
  const pen = document.createElement("canvas").getContext("2d");
  const fitPaths = (host) => {
    for (const node of host.querySelectorAll(".path")) {
      const wide = node.clientWidth;
      pen.font = getComputedStyle(node).font;
      if (wide) node.textContent = shorter(node.title, (text) => pen.measureText(text).width <= wide);
    }
  };
  /** The end of a long path says where one is. */
  const toItsEnd = (field) => { if (field) field.scrollLeft = field.scrollWidth; };
  addEventListener("resize", () => { fitPaths(document); toItsEnd(at("sheet").querySelector("input")); });
  const pathLines = (paths) => (paths || "").split("\n").filter(Boolean).map((path) => el("p.path", { title: path }, path));

  const row = (r) => {
    const name = r.title || r.path;
    const node = el(`div.row${r.pick ? ".pick" : ""}`, { "data-mark": r.mark, "data-chosen": r.chosen },
      icon(r.icon),
      el("div", {}, r.title && el("b", {}, r.title), pathLines(r.path), r.text.map((t) => el("p", {}, t))),
      { good: icon("tick", "mark"), warn: icon("warn", "mark"), bad: icon("cross", "mark") }[r.mark] || el("span"),
      r.button && button(r.button, "word"));
    if (r.pick) node.prepend(el("button.cover", { role: "radio", "aria-checked": String(r.chosen), "aria-label": name, onclick: () => press(r.pick.act) }));
    return node;
  };

  // ---- the page

  const words = (p) => [
    p.step && el("p.eyebrow", {}, p.step),
    headline(`h1.h1${p.title.length > 13 ? ".long" : ""}`, p.title),
    (p.text.length || p.path) && el("div.text", {}, p.text.map((t) => el("p", {}, t)), pathLines(p.path)),
  ];

  let run = null; // the parts of the running view that change
  const drawRun = (r) => {
    if (!run) {
      run = { big: el("p.big"), bar: el("i"), numbers: [el("span"), el("span"), el("span")], now: el("p.now"), stages: el("ol.stages") };
      run.meter = el("div.meter", { role: "progressbar", "aria-valuemin": 0, "aria-valuemax": 100 }, run.bar);
      run.node = el("div.run", {}, run.big, el("div", {}, run.meter, el("div.numbers", {}, run.numbers)), el("div.run-foot", {}, run.now, run.stages));
    }
    if (run.node.parentNode !== at("strip")) { at("strip").key = "run"; at("strip").replaceChildren(run.node); }
    const put = (node, text) => { if (node.textContent !== text) node.textContent = text; };
    put(run.big, `${r.percent}%`);
    run.meter.setAttribute("aria-valuenow", r.percent);
    run.meter.classList.toggle("halted", r.halted);
    run.bar.style.transform = `scaleX(${r.at / 100})`;
    [r.left, r.middle, r.right].forEach((text, i) => put(run.numbers[i], text));
    put(run.now, r.now);
    fill(run.stages, r.stages, () => r.stages.map((s, i) => el("li", { "data-mark": s.mark }, s.mark === "done" ? icon("tick") : el("span", {}, String(i + 1)), s.title)));
  };

  const next = (steps) => el("ol.next", {}, steps.map((s) =>
    el("li", {}, shapes[s.mark] ? icon(s.mark) : el("span.no", {}, s.mark), el("div", {}, el("b", {}, s.title), s.path ? pathLines(s.path) : el("p", {}, s.text)))));

  let page = null;
  const draw = (p) => {
    const arrives = !page || page.page !== p.page;
    if (arrives || page.title !== p.title) rest(300);
    page = p;
    root.dataset.form = p.form;
    fill(at("back"), p.back, () => p.back && (() => { const b = button(p.back, "word"); b.prepend(icon("back")); return b; })());
    const other = fill(at("words"), [p.step, p.title, p.text, p.path, p.main, p.others], () => {
      const focused = document.activeElement?.closest("#words .buttons") && document.activeElement.textContent;
      const nodes = [...words(p), buttons(p.main, p.others)];
      if (focused) queueMicrotask(() => [...at("words").querySelectorAll("button")].find((b) => b.textContent === focused)?.focus({ preventScroll: true }));
      return nodes;
    });
    if (other) fitPaths(at("words"));
    at("side").toggleAttribute("data-choice", p.rows.some((r) => r.pick));
    if (p.rows.some((r) => r.pick)) at("side").setAttribute("role", "radiogroup"); else at("side").removeAttribute("role");
    fillRows(at("side"), p.rows, (r) => { const node = row(r); if (p.page === "where" && !r.pick) node.classList.add("cannot"); return node; });
    fitPaths(at("side"));
    if (p.run) drawRun(p.run); else if (fill(at("strip"), p.steps, () => p.steps.length && next(p.steps))) fitPaths(at("strip"));
    drawSheet(p.sheet);
    scene(p.picture);
    if (arrives) for (const part of ["words", "side", "strip"]) {
      at(part).classList.remove("arrive");
      void at(part).offsetWidth;
      at(part).classList.add("arrive");
    }
  };

  // ---- what lies over it

  let before = null; // where the person was
  const drawSheet = (s) => {
    const host = at("sheet");
    if (!s) {
      if (host.hidden) return;
      host.hidden = true;
      host.key = null;
      host.replaceChildren();
      at("all").inert = false;
      if (before?.isConnected) before.focus({ preventScroll: true });
      return;
    }
    const opens = host.hidden || host.title_ !== s.title;
    if (host.hidden) before = document.activeElement;
    host.title_ = s.title;
    if (opens) rest(s.asks ? 550 : 300);
    const down = opens ? 0 : host.querySelector(".rows")?.scrollTop || 0;
    const other = host.field !== s.field;
    const typed = other ? null : host.querySelector("input")?.value;
    host.field = s.field;
    if (!fill(host, s, () => box(s, typed))) return;
    host.hidden = false;
    at("all").inert = true;
    const rows = host.querySelector(".rows");
    if (rows) rows.scrollTop = other ? 0 : down;
    fitPaths(host);
    const first = s.field !== null ? host.querySelector("input") : host.querySelector(".btn.main") || host.querySelector("button");
    first?.focus({ preventScroll: true });
    if (first?.value) { first.setSelectionRange(first.value.length, first.value.length); toItsEnd(first); }
  };

  const box = (s, typed) => {
    const field = s.field !== null && el("input", { value: typed ?? s.field, placeholder: "D:\\Folder", "aria-label": "Path of a folder", spellcheck: "false", autocomplete: "off" });
    const go = () => { if (field.value.trim()) tell({ do: "into", path: field.value }); };
    if (field) field.addEventListener("keydown", (e) => { if (e.key === "Enter") go(); });
    return el("div.sheet-box", { role: "dialog", "aria-modal": "true", "aria-label": s.title },
      headline("h2.h2", s.title),
      s.text.length > 0 && el("div.text", {}, s.text.map((t) => el("p", {}, t))),
      field && el("div.field", {}, field, el("button.btn", { onclick: go }, "Open")),
      s.steps.length > 0 && el("ol.steps", {}, s.steps.map((t, i) => el("li", {}, el("span.no", {}, String(i + 1)), el("span", {}, t)))),
      (s.rows.length > 0 || field) && el(`div.rows${field ? ".folders" : ""}`, {}, s.rows.map(row)),
      buttons(s.main, s.others));
  };

  addEventListener("keydown", (e) => {
    if (e.key !== "Escape") return;
    if (page?.sheet && !page.sheet.asks) tell({ do: "close" });
    else if (!page?.sheet && page?.back) tell(page.back.act);
  });
  at("sheet").addEventListener("pointerdown", (e) => { if (e.target === at("sheet") && page?.sheet && !page.sheet.asks) tell({ do: "close" }); });

  // ---- the picture behind it, if the program was packed with some (tools/pc/pack_setup.py)

  // Where the person stands in a picture of 2868 x 1320: left, top, width and height in percent.
  const people = { files: [46.59, 7.71, 37.24, 106.29], story: [41.09, 5.67, 50.35, 98.33], "tour-1": [52.34, 5.52, 33.44, 98.48], support: [41.17, 7.05, 32.91, 97.95] };
  const there = new Set(window.PICTURES || []);
  // The window has the icon of the program's file.
  if (there.has("icon.png")) document.querySelector("link[rel=icon]").href = "pictures/icon.png";
  let shown = null;
  const place = () => {
    // The person stands in the middle of the bright side; what is missing on the left lies under the dark one.
    for (const slot of document.querySelectorAll(".slot")) {
      const [left, , width] = people[slot.dataset.name];
      const high = Math.max(innerHeight, innerWidth * 0.4603);
      const wide = (high * 2868) / 1320;
      const middle = ((left + width / 2) / 100) * wide;
      const from = Math.max(innerWidth - wide, Math.min(innerWidth * 0.4, innerWidth * 0.745 - middle));
      Object.assign(slot.style, { width: `${wide}px`, height: `${high}px`, left: `${from}px`, top: `${(innerHeight - high) / 2}px` });
    }
  };
  const scene = (name) => {
    if (name === shown || !people[name] || !there.has(`${name}-back.webp`)) return;
    shown = name;
    const slot = (host, ...imgs) => { const node = el("div.slot", { "data-name": name }, ...imgs); at("scene").querySelector(host).append(node); return node; };
    const back = el("img", { src: `pictures/${name}-back.webp`, alt: "" });
    const person = el("img", { src: `pictures/${name}-person.webp`, alt: "" });
    ["left", "top", "width", "height"].forEach((side, i) => { person.style[side] = `${people[name][i]}%`; });
    // In a wide window the picture begins a little to the right of the left edge; its mirror goes on from there.
    const on = el("img.on-the-left", { src: back.src, alt: "" });
    const slots = [slot(".places", back, on), slot(".people", person)];
    place();
    Promise.all([back, on, person].map((img) => img.decode().catch(() => {}))).then(() => {
      if (shown !== name) { slots.forEach((s) => s.remove()); return; }
      document.querySelectorAll(".slot.on").forEach((old) => { old.classList.remove("on"); setTimeout(() => old.remove(), 450); });
      slots.forEach((s) => s.classList.add("on"));
      at("scene").classList.add("pictured");
    });
  };
  addEventListener("resize", place);

  // ---- the name: both lines begin and end on the same point, measured by the ink of the letters, as in the app

  const brand = () => {
    const [name, by] = at("brand").querySelectorAll("text");
    const [title, line] = ["BareMetal VI", `Setup for your PC \u00b7 Version ${page.version}`];
    const faces = getComputedStyle(root);
    const [head, read] = ["--font-display", "--font-text"].map((n) => faces.getPropertyValue(n).trim());
    const rem = parseFloat(faces.fontSize);
    const bar = document.querySelector(".bar").offsetHeight;
    const large = 240;
    const ink = (family, weight, text) => {
      const pen = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
      const font = `${weight} ${large}px ${family}`;
      pen.font = font;
      const width = Math.ceil(pen.measureText(text).width) + 40;
      Object.assign(pen.canvas, { width, height: large * 1.5 });
      pen.font = font;
      pen.fillText(text, 20, large);
      const { data } = pen.getImageData(0, 0, width, large * 1.5);
      let [left, right, top] = [width, 0, large];
      for (let i = 3, n = 0; i < data.length; i += 4, n += 1) {
        if (data[i] < 128) continue;
        const x = n % width;
        left = Math.min(left, x);
        right = Math.max(right, x + 1);
        top = Math.min(top, Math.floor(n / width));
      }
      const letters = [...text];
      return { from: (left - 20) / large, wide: (right - left) / large, up: (large - top) / large, gaps: letters.length - 1,
        starts: letters.map((l, i) => (pen.measureText(letters.slice(0, i + 1).join("")).width - pen.measureText(l).width) / large) };
    };
    const [a, b] = [ink(head, 700, title), ink(read, 500, line)];
    const [large1, small] = [2.45 * rem, 0.86 * rem];
    const wide = Math.max(a.wide * large1, b.wide * small);
    const between = 0.62 * rem;
    const top = (bar - a.up * large1 - between - b.up * small) / 2;
    at("brand").setAttribute("viewBox", `0 0 ${wide} ${bar}`);
    Object.assign(at("brand").style, { width: `${wide}px`, height: `${bar}px`, left: `${(innerWidth - wide) / 2}px` });
    const put = (node, text, size, weight, family, m, y) => {
      const vi = node === name ? text.lastIndexOf(" VI") + 1 : 0;
      if (vi) {
        const span = document.createElementNS("http://www.w3.org/2000/svg", "tspan");
        span.setAttribute("class", "brand-vi");
        span.textContent = text.slice(vi);
        node.replaceChildren(text.slice(0, vi), span);
      } else node.textContent = text;
      const space = (wide - m.wide * size) / m.gaps;
      Object.assign(node.style, { fontFamily: family, fontWeight: weight, fontSize: `${size}px` });
      const xs = m.starts.map((s, i) => (s * size - m.from * size + i * space).toFixed(3));
      if (vi) { node.setAttribute("x", xs.slice(0, vi).join(" ")); node.querySelector("tspan").setAttribute("x", xs.slice(vi).join(" ")); }
      else node.setAttribute("x", xs.join(" "));
      node.setAttribute("y", y.toFixed(2));
    };
    put(name, title, large1, 700, head, a, top + a.up * large1);
    put(by, line, small, 500, read, b, top + a.up * large1 + between + b.up * small);
  };
  addEventListener("resize", () => page && brand());

  // ---- the line to the program

  let over = false;
  let lost = 0;
  /** The program has ended. Only the page itself can still say so. */
  const ended = (title, text) => {
    if (over) return;
    over = true;
    clearTimeout(lost);
    window.close();
    draw({ ...page, page: "over", form: "open", step: "BareMetal VI Setup", title, text, main: null, others: [], back: null, rows: [], steps: [], run: null, sheet: null, busy: false });
  };

  let asked = false; // closing the window while something is copied asks once
  addEventListener("beforeunload", (e) => {
    if (over || asked || !page?.busy) return;
    asked = true;
    e.preventDefault();
    // The browser has words of its own for the question. Whoever stays reads here what is true.
    setTimeout(() => toast("You can close this window. The copy goes on without it."), 600);
  });

  const faces = Promise.race([
    Promise.all([document.fonts.load('700 40px "BM Head"', "BareMetal VI"), document.fonts.load('500 16px "BM Text"', "Setup")]),
    new Promise((done) => setTimeout(done, 1500)),
  ]);
  const line = new EventSource("events");
  line.onmessage = async ({ data }) => {
    clearTimeout(lost);
    lost = 0;
    const said = JSON.parse(data);
    await faces;
    const first = !page;
    draw(said);
    if (first) { brand(); requestAnimationFrame(() => root.classList.add("ready")); }
  };
  line.addEventListener("over", () => { line.close(); if (page) ended("Closed", ["Setup has ended. You can close this window."]); });
  line.onerror = () => {
    if (over || lost) return;
    lost = setTimeout(() => {
      line.close();
      if (page) ended("Closed", ["The program is not running any more.", "Start BareMetal VI Setup again. A copy then goes on where it was."]);
    }, 5000);
  };
})();
