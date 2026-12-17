const nav = document.querySelector("#nav");
const menu = document.querySelector("#menu");
const guides = nav.querySelector("details");
function toggleMenu(open) {
  menu.setAttribute("aria-expanded", open);
  menu.querySelector("use").setAttribute("href", `/art/icons.svg#${open ? "close" : "menu"}`);
  nav.classList.toggle("visible", open);
}
menu.addEventListener("click", () => toggleMenu(!nav.classList.contains("visible")));
document.addEventListener("click", ({ target }) => {
  if (!target.closest(".guides summary")) guides.open = false;
  if (!target.closest("#menu, .guides summary")) toggleMenu(false);
});
document.addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  if (guides.open) {
    guides.open = false;
    guides.querySelector("summary").focus();
  } else if (nav.classList.contains("visible")) {
    toggleMenu(false);
    menu.focus();
  }
});

const code = document.getElementById("quick");
const commands = {
  shell: ["curl", code.textContent],
  brew: ["brew", "brew install deepanshumishraa/tap/leaf"],
  windows: ["pwsh", "irm https://leaf.dipxsy.app/install.ps1 | iex"],
  cargo: ["cargo", "cargo install leaf-reader --locked --git https://github.com/DeepanshuMishraa/leaf"],
};
const picker = document.querySelector(".picker");
const trigger = picker.querySelector(".method");
const list = document.getElementById("methods");
const items = [...list.children];
function install(option) {
  const [label, command] = commands[option.dataset.method];
  for (const item of list.querySelectorAll("button")) item.setAttribute("aria-checked", item === option);
  trigger.querySelector("span").textContent = label;
  trigger.setAttribute("aria-label", `Install with ${option.querySelector("span").firstChild.textContent}`);
  code.textContent = command;
  resetInstallCopy();
}
function openPicker() {
  list.hidden = false;
  trigger.setAttribute("aria-expanded", "true");
  const rect = trigger.getBoundingClientRect();
  list.classList.toggle("above", innerHeight - rect.bottom < list.offsetHeight + 20 && rect.top > list.offsetHeight + 20);
  list.querySelector('[aria-checked="true"]').focus({ preventScroll: true });
}
function closePicker(restore = false) {
  list.hidden = true;
  trigger.setAttribute("aria-expanded", "false");
  if (restore) trigger.focus({ preventScroll: true });
}
trigger.addEventListener("click", () => list.hidden ? openPicker() : closePicker(true));
trigger.addEventListener("contextmenu", (event) => {
  event.preventDefault();
  openPicker();
});
list.addEventListener("click", (event) => {
  const item = event.target.closest("button");
  if (!item) return;
  install(item);
  closePicker(true);
});
picker.addEventListener("keydown", (event) => {
  const index = items.indexOf(document.activeElement);
  const targets = { ArrowDown: index + 1, ArrowUp: index - 1, Home: 0, End: items.length - 1 };
  if (event.key === "Escape") closePicker(true);
  if (!Object.hasOwn(targets, event.key)) return;
  event.preventDefault();
  if (list.hidden) openPicker();
  else items[(targets[event.key] + items.length) % items.length].focus();
});
for (const type of ["pointerdown", "focusin"]) {
  document.addEventListener(type, (e) => {
    if (!list.hidden && !picker.contains(e.target)) closePicker();
  });
}

let messageTimer;
function notify(text, duration = 2000) {
  const toast = document.getElementById("toast");
  clearTimeout(messageTimer);
  toast.hidden = false;
  toast.textContent = text;
  messageTimer = setTimeout(() => toast.hidden = true, duration);
}

function copyCommand(source) {
  const copy = source.nextElementSibling;
  const label = copy.getAttribute("aria-label");
  let timer;
  function reset() {
    clearTimeout(timer);
    copy.classList.remove("done");
    copy.dataset.tip = "Copy";
    copy.setAttribute("aria-label", label);
    copy.querySelector("use").setAttribute("href", "/art/icons.svg#copy");
  }
  copy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(source.textContent);
      clearTimeout(timer);
      copy.classList.add("done");
      copy.querySelector("use").setAttribute("href", "/art/icons.svg#check");
      copy.dataset.tip = "Copied!";
      copy.setAttribute("aria-label", "Command copied");
      timer = setTimeout(reset, 1650);
    } catch {
      window.getSelection().selectAllChildren(source);
      notify("Command selected. Use your device’s copy action.");
    }
  });
  return reset;
}
const resetInstallCopy = copyCommand(code);
if (/Windows/.test(navigator.userAgent)) install(list.querySelector('[data-method="windows"]'));

copyCommand(document.getElementById("rex-command"));
const palette = document.querySelector(".rex-palette");
const filter = palette.querySelector("input");
const actions = palette.querySelectorAll("a");
const status = palette.querySelector("p");
const hint = status.textContent;
filter.parentElement.hidden = false;
filter.addEventListener("input", () => {
  const terms = filter.value.trim().toLowerCase().split(/\s+/);
  for (const action of actions) {
    const name = action.textContent.toLowerCase();
    action.hidden = !terms.every(term => name.includes(term));
  }
  palette.querySelector("nav").scrollTop = 0;
  status.textContent = palette.querySelector("a:not([hidden])") ? hint : "No matching actions. Try “docs” or “git”.";
});
palette.addEventListener("keydown", event => {
  const visible = [...actions].filter(action => !action.hidden);
  if (event.target === filter && event.key === "Enter") visible[0]?.click();
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
  event.preventDefault();
  const index = visible.indexOf(event.target) + (event.key === "ArrowDown" ? 1 : -1);
  (visible[index] || filter).focus();
});

copyCommand(document.getElementById("manager-command"));
const clock = document.querySelector(".clock");
const time = document.getElementById("clock-time");
const hands = clock.querySelectorAll(".alarm path");
const clockCommand = document.getElementById("clock-command");
const resetClockCopy = copyCommand(clockCommand);
const zones = ["Asia/Kolkata", "Asia/Tokyo", "America/New_York", "Europe/London", "Australia/Sydney"];
let zone = 0;
let format;
let tick;
function showTime() {
  const now = new Date();
  time.textContent = format.format(now);
  time.dateTime = now.toISOString();
  const [h, m, s] = time.textContent.split(":").map(Number);
  const angles = [(h % 12) * 30 + m / 2, m * 6 + s / 10, s * 6];
  hands.forEach((hand, i) => hand.setAttribute("transform", `rotate(${angles[i]} 320 469)`));
}
function changeZone(delta) {
  zone = (zone + delta + zones.length) % zones.length;
  const timeZone = zones[zone];
  format = new Intl.DateTimeFormat("en-GB", { timeZone, timeStyle: "medium", hourCycle: "h23" });
  clock.querySelector(".cities span").textContent = timeZone.split("/")[1].replaceAll("_", " ");
  clockCommand.textContent = `leaf clock --timezone ${timeZone}`;
  resetClockCopy();
  showTime();
}
clock.querySelectorAll(".cities button").forEach((button, i) => {
  button.addEventListener("click", () => changeZone(i === 0 ? -1 : 1));
});
changeZone(0);
new IntersectionObserver(([entry]) => {
  clearInterval(tick);
  if (!entry.isIntersecting) return;
  showTime();
  tick = setInterval(showTime, 1000);
}).observe(clock);

const collage = document.querySelector(".collage");
for (const sticker of collage.querySelectorAll(".sticker")) {
  let start;
  let moved = false;
  sticker.addEventListener("pointerdown", (e) => {
    if (!e.isPrimary || e.button !== 0 || start) return;
    sticker.classList.remove("park");
    sticker.setPointerCapture(e.pointerId);
    start = e;
    moved = false;
  });
  sticker.addEventListener("pointermove", (e) => {
    if (start?.pointerId !== e.pointerId) return;
    const x = e.clientX - start.clientX;
    const y = e.clientY - start.clientY;
    if (!moved && Math.hypot(x, y) < 4) return;
    moved = true;
    sticker.classList.add("drag");
    sticker.style.setProperty("--x", `${x}px`);
    sticker.style.setProperty("--y", `${y}px`);
  });
  sticker.addEventListener("lostpointercapture", (e) => {
    if (start?.pointerId !== e.pointerId) return;
    start = null;
    sticker.classList.remove("drag");
    sticker.classList.add("park");
    sticker.style.removeProperty("--x");
    sticker.style.removeProperty("--y");
  });
  sticker.addEventListener("click", (e) => {
    if (moved && e.detail) return;
    document.querySelector(`#${sticker.dataset.shot} a[href^="/shots/"]`).click();
  });
}

function followLink() {
  const item = document.getElementById(location.hash.slice(1));
  if (item?.matches(".catalog details")) item.open = true;
}
followLink();
window.addEventListener("hashchange", followLink);

const preview = document.getElementById("preview");
function showShot(src, title, alt) {
  const image = preview.querySelector("img");
  image.src = src;
  image.alt = alt;
  document.getElementById("shot-title").textContent = title;
  preview.showModal();
}
for (const link of document.querySelectorAll('a[href^="/shots/"]')) {
  link.addEventListener("click", (e) => {
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    const title = link.closest("details").querySelector("summary").textContent;
    showShot(link.href, title, `Leaf: ${title}`);
  });
}
preview.querySelector("button").addEventListener("click", () => preview.close());
for (const dialog of document.querySelectorAll("dialog")) {
  dialog.addEventListener("click", (e) => {
    if (e.target === dialog) dialog.close();
  });
}

export { notify, showShot };
