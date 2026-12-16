import { showShot } from "./home.js";

const deck = document.querySelector(".deck");
const cards = deck.querySelector(".cards");
const feature = document.getElementById("feature");
const position = document.getElementById("position");
const play = document.getElementById("play");
const preview = document.getElementById("preview");
const reduced = matchMedia("(prefers-reduced-motion: reduce)");
const shots = [
  ["design", "Design canvas in Rex with three login screens and feedback pins"],
  ["review", "A Rust diff with additions and deletions highlighted side by side"],
  ["read", "Transformer diagram from a research paper opened in Leaf"],
  ["simulator", "An iPhone simulator beside Claude Code in Rex"],
  ["board", "A notification service architecture drawn on the whiteboard"],
  ["data", "SQL results ranked by copies sold in a bookshop database"],
  ["audio", "A song playing in Leaf with a spectrum and seek bar"],
  ["prs", "A GitHub pull request with checks, description and a comparison table"],
  ["agent", "Selected lines of a diff and a question for the coding agent"],
  ["android", "Android Emulator beside Claude Code in Rex"],
  ["sheets", "A sales spreadsheet with a selection in the Total column"],
  ["models", "A 3D model of a robotic arm"],
  ["browser", "Leaf’s WebKit browser in a Rex pane"],
].map(([id, alt], i) => {
  const section = document.getElementById(id);
  const src = section.querySelector('a[href^="/shots/"]').href;
  const name = section.querySelector("summary").textContent;
  const card = i ? document.createElement("button") : cards.firstElementChild;
  if (i) {
    card.className = "sheet";
    const img = new Image();
    img.alt = alt;
    img.draggable = false;
    img.src = src;
    card.append(img);
    cards.append(card);
  }
  card.addEventListener("click", () => {
    if (i === current) showShot(src, name, alt);
    else step(Number(card.dataset.depth));
  });
  return { id, name, card };
});

let current = 0;
let running = !reduced.matches;
let visible = false;
let hovering = false;
const duration = 6200;
const timer = play.querySelector("circle").animate(
  [{ strokeDashoffset: 1 }, { strokeDashoffset: 0 }],
  { duration, fill: "both" },
);
timer.pause();
function playback() {
  play.setAttribute("aria-label", running ? "Pause slideshow" : "Play slideshow");
  play.querySelector("use").setAttribute("href", `/art/icons.svg#${running ? "pause" : "play"}`);
  play.querySelector(".timer").style.visibility = reduced.matches ? "hidden" : "visible";
  if (running && visible && !hovering && !preview.open && !document.hidden) timer.play();
  else timer.pause();
}
function step(direction) {
  const count = shots.length;
  current = (current + direction + count) % count;
  const active = shots[current];
  const focused = cards.contains(document.activeElement) && document.activeElement.matches(":focus-visible");
  for (const [i, { card }] of shots.entries()) {
    const half = Math.floor(count / 2);
    const depth = (i - current + count + half) % count - half;
    card.dataset.depth = depth;
    card.inert = Math.abs(depth) > 1;
    card.tabIndex = depth ? -1 : 0;
    card.setAttribute("aria-label", `${depth ? "Show" : "Enlarge"} ${shots[i].name} screenshot`);
  }
  if (focused) active.card.focus({ preventScroll: true });
  feature.href = `#${active.id}`;
  feature.textContent = active.name;
  position.textContent = `${String(current + 1).padStart(2, "0")} / ${count}`;
  timer.currentTime = 0;
  playback();
}
timer.onfinish = () => step(1);
play.addEventListener("click", () => {
  running = !running;
  playback();
});
document.getElementById("previous").addEventListener("click", () => step(-1));
document.getElementById("next").addEventListener("click", () => step(1));
deck.addEventListener("keydown", (e) => {
  if (e.key === "ArrowLeft") step(-1);
  if (e.key === "ArrowRight") step(1);
});
let start;
cards.addEventListener("touchstart", (e) => {
  start = e.touches.length === 1 ? e.touches[0] : null;
}, { passive: true });
cards.addEventListener("touchend", (e) => {
  if (!start) return;
  const { clientX, clientY } = e.changedTouches[0];
  const delta = clientX - start.clientX;
  if (Math.abs(delta) > 45 && Math.abs(delta) > Math.abs(clientY - start.clientY)) step(delta < 0 ? 1 : -1);
  start = null;
});
cards.addEventListener("pointerenter", (e) => {
  hovering = e.pointerType === "mouse";
  playback();
});
cards.addEventListener("pointerleave", () => { hovering = false; playback(); });
new IntersectionObserver(([entry]) => {
  visible = entry.isIntersecting;
  playback();
}).observe(deck);
new MutationObserver(playback).observe(preview, { attributes: true, attributeFilter: ["open"] });
document.addEventListener("visibilitychange", playback);
reduced.addEventListener("change", () => { running = !reduced.matches; playback(); });
step(0);
