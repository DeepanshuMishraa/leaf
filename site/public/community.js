import { notify } from "./home.js";

const github = document.getElementById("github");
const [, owner, repo] = new URL(github.href).pathname.split("/");
const login = /^[a-z\d](?:[a-z\d]|-(?=[a-z\d])){0,38}$/i;
const domain = /^(?=.{1,253}$)(?:[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?\.)+[a-z]{2,63}$/;
const element = (tag, props) => Object.assign(document.createElement(tag), props);

async function json(url, options) {
  const res = await fetch(url, options);
  if (!res.ok) throw new Error(`${url}: ${res.status}`);
  return res.json();
}
async function project(path, select, ttl = 3600000) {
  const key = `leaf:github:${owner}/${repo}${path}`;
  let cached;
  try { cached = JSON.parse(localStorage.getItem(key)); } catch {}
  if (cached?.expires > Date.now()) return cached.value;
  try {
    const value = select(await json(`https://api.github.com/repos/${owner}/${repo}${path}`));
    try { localStorage.setItem(key, JSON.stringify({ value, expires: Date.now() + ttl })); } catch {}
    return value;
  } catch (error) {
    if (cached) return cached.value;
    throw error;
  }
}
async function stars() {
  const count = await project("", data => data.stargazers_count, 300000)
    .catch(() => json(`https://img.shields.io/github/stars/${owner}/${repo}.json`).then(data => data.message));
  if (!/^\d+(?:\.\d+)?[km]?$/i.test(count)) return;
  github.setAttribute("aria-label", `Leaf on GitHub, ${count} stars`);
  github.dataset.tip = `${count} stars on GitHub`;
  github.querySelector("span").textContent = /^\d+$/.test(count)
    ? new Intl.NumberFormat("en").format(count) : count;
  github.querySelector(".star").removeAttribute("hidden");
}
stars().catch(() => {});

function picture(person, size, company = false) {
  const initial = element("span", { className: "initial" });
  initial.dataset.letter = [...person.name][0].toUpperCase();
  initial.style.width = initial.style.height = `${size}px`;
  initial.setAttribute("aria-hidden", "true");
  if (!company && !person.github) return initial;
  const image = element("img", { alt: "", width: size, height: size, loading: "lazy" });
  image.addEventListener("error", () => image.replaceWith(initial), { once: true });
  image.src = company
    ? person.logo || `/api/favicon?domain=${encodeURIComponent(person.domain)}`
    : `https://avatars.githubusercontent.com/${encodeURIComponent(person.github)}?s=${size * 2}`;
  return image;
}

const contributors = document.getElementById("people");
const publishedContributors = [
  "cheetahbyte", "husseymarcos", "J4ck1e2000", "elonnzhang", "walterkarabin", "jensenojs",
  "weirdo-adam", "jstettner", "shiftregister-vg", "wesalvaro", "Xon333", "musingfox",
  "0x7A6B2E63", "ignatov", "mifwar", "daniellockyer", "MaxBoiko21", "Andss-ye",
  "alleneubank", "rawnly", "lingengyuan", "Azd325", "breaddaerb", "surajssc1232",
  "narayanananth26", "ArjunMal1311", "SLatz18",
];
const seen = new Set([owner.toLowerCase()]);
function usernames(people) {
  return people.filter(person => person?.type === "User").map(person => person.login);
}
function credit(names) {
  for (const name of names) {
    if (typeof name !== "string" || !login.test(name) || /claude/i.test(name)) continue;
    const key = name.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    const link = element("a", { href: `https://github.com/${name}`, ariaLabel: `@${name}` });
    link.dataset.tip = `@${name}`;
    link.append(picture({ name, github: name }, 46));
    contributors.append(link);
  }
}
project("/contributors?per_page=100", usernames).then(credit).catch(() => credit(publishedContributors));
project("/commits?per_page=100", commits => usernames(commits.map(c => c.author))).then(credit).catch(() => {});

const validName = (s) => typeof s?.name === "string" && s.name.trim();
const validPerson = (s) => validName(s) && (!s.github || login.test(s.github));
const validCompany = (c) => validName(c) && domain.test(c.domain);
function companyLink(company, size) {
  const href = company.url?.startsWith("https://") ? company.url : `https://${company.domain}`;
  const link = element("a", { href, rel: "sponsored noopener" });
  link.dataset.tip = href.replace(/^https:\/\//, "").replace(/\/$/, "");
  link.append(picture(company, size, true), company.name);
  return link;
}
function render(people, companies) {
  const backers = document.getElementById("backers");
  const join = element("a", { className: "add-company", href: "/sponsor?as=company", ariaLabel: "Sponsor as a company" });
  join.dataset.tip = "Add your company";
  const plus = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  const use = document.createElementNS(plus.namespaceURI, "use");
  use.setAttribute("href", "/art/icons.svg#plus");
  plus.classList.add("icon");
  plus.append(use);
  join.append(plus);
  backers.hidden = false;
  backers.replaceChildren(...companies.slice(0, 6).map(c => companyLink(c, 21)));
  if (companies.length) backers.prepend(element("span", { textContent: "Backed by" }));
  else join.append("Add your company");
  if (companies.length > 6) backers.append(element("a", { href: "#companies", textContent: `+${companies.length - 6}` }));
  backers.append(join);
  document.getElementById("company-list").replaceChildren(...companies.map(c => companyLink(c, 28)));
  document.getElementById("sponsor-list").replaceChildren(...people.map(person => {
    const name = person.github ? element("a", { href: `https://github.com/${person.github}` }) : element("span");
    if (person.github) name.dataset.tip = `@${person.github}`;
    name.append(picture(person, 30), person.name);
    return name;
  }));
}

const params = new URLSearchParams(location.search);
const pendingKey = "leaf-sponsor-pending";
let pending;
if (params.has("sponsor")) {
  const status = params.get("status");
  if (status === "succeeded") {
    try {
      const stored = JSON.parse(sessionStorage.getItem(pendingKey));
      if (stored?.kind === "company" ? validCompany(stored) : validPerson(stored)) pending = stored;
    } catch {}
  }
  notify(status === "failed" || status === "cancelled"
    ? "Payment didn’t go through. Nothing was charged."
    : "Thank you for sponsoring Leaf. Check your email for your Discord invite.", 6500);
  history.replaceState(null, "", location.pathname + location.hash);
}

function includePending(people, companies) {
  if (pending.kind === "company") {
    if (companies.some(c => c.domain === pending.domain && (!c.url || c.name === pending.name))) return true;
    companies.push({ name: pending.name, domain: pending.domain });
  } else {
    if (people.some(p => pending.github
      ? p.github?.toLowerCase() === pending.github.toLowerCase()
      : !p.github && p.name === pending.name)) return true;
    people.unshift(pending);
  }
  return false;
}
async function sponsors(tries = 20) {
  try {
    const wall = await json("/api/sponsors", pending ? { cache: "no-store" } : {});
    const people = (Array.isArray(wall) ? wall : wall.people || []).filter(validPerson);
    const companies = (wall.companies || []).filter(validCompany);
    if (pending && includePending(people, companies)) {
      pending = null;
      try { sessionStorage.removeItem(pendingKey); } catch {}
    }
    render(people, companies);
  } catch (error) {
    console.warn("Sponsor list unavailable.", error);
  }
  if (pending && tries > 1) setTimeout(() => sponsors(tries - 1), 4000);
}
if (pending) {
  const people = [], companies = [];
  includePending(people, companies);
  render(people, companies);
}
sponsors();
