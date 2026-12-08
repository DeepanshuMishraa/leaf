// The sponsor wall. Dodo calls POST /api/dodo-webhook when a payment clears;
// each sponsor payment is kept in the SPONSORS KV namespace, keyed by payment
// id so a retried webhook can't count twice. GET /api/sponsors lists them as
// { people, companies }. Companies are described in company.js.
//
// Secret (wrangler secret put):
//   DODO_WEBHOOK_SECRET  signing secret from Dashboard → Developer → Webhooks
// Binding:
//   SPONSORS             a KV namespace (see wrangler.jsonc)

import { isDomain } from "./company.js";

const GITHUB_LOGIN = /^[a-z\d](?:[a-z\d]|-(?=[a-z\d])){0,38}$/i;
const TOLERANCE_S = 5 * 60;

const json = (status, body, headers = {}) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json; charset=utf-8", ...headers } });

const fromBase64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
const toBase64 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf)));

/** Standard Webhooks check: HMAC-SHA256 over "id.timestamp.body", any v1 signature may match. */
const verify = async (headers, body, secret) => {
  const id = headers.get("webhook-id");
  const ts = headers.get("webhook-timestamp");
  const sigs = headers.get("webhook-signature");
  if (!id || !ts || !sigs) return "missing webhook-id, webhook-timestamp or webhook-signature";
  const age = Math.abs(Date.now() / 1000 - Number(ts));
  if (!Number.isFinite(age) || age > TOLERANCE_S) return `timestamp ${ts} is outside the ${TOLERANCE_S}s window`;
  const key = await crypto.subtle.importKey(
    "raw", fromBase64(secret.replace(/^whsec_/, "")), { name: "HMAC", hash: "SHA-256" }, false, ["sign"],
  );
  const expected = toBase64(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`${id}.${ts}.${body}`)));
  const ok = sigs.split(" ").some((part) => {
    const [version, sig] = part.split(",");
    return version === "v1" && sig?.length === expected.length && crypto.subtle.timingSafeEqual(
      new TextEncoder().encode(sig), new TextEncoder().encode(expected),
    );
  });
  return ok ? null : "no signature matched";
};

export const webhook = async (request, env) => {
  if (request.method !== "POST") return json(405, { error: "Use POST." });
  if (!env.DODO_WEBHOOK_SECRET || !env.SPONSORS) {
    console.error("webhook: missing config", { secret: Boolean(env.DODO_WEBHOOK_SECRET), kv: Boolean(env.SPONSORS) });
    // A 5xx makes Dodo retry, so payments that land before setup still count.
    return json(503, { error: "Sponsor storage isn't configured." });
  }
  const body = await request.text();
  const problem = await verify(request.headers, body, env.DODO_WEBHOOK_SECRET);
  if (problem) {
    console.warn("webhook: rejected", problem);
    return json(401, { error: "Invalid signature." });
  }

  let event;
  try {
    event = JSON.parse(body);
  } catch {
    return json(400, { error: "Body isn't JSON." });
  }
  const data = event?.data;
  const meta = data?.metadata;
  // Only sponsor payments go on the wall; acknowledge everything else.
  const company = meta?.kind === "company";
  if (event?.type !== "payment.succeeded" || (meta?.kind !== "sponsor" && !company)) {
    return json(200, { ok: true, skipped: true });
  }

  const name = typeof meta.name === "string" ? meta.name.trim().slice(0, 80) : "";
  const github = !company && typeof meta.github === "string" && GITHUB_LOGIN.test(meta.github) ? meta.github : "";
  const domain = company && isDomain(meta.domain) ? meta.domain : "";
  if (typeof data.payment_id !== "string" || !name || (company && !domain)) {
    console.error("webhook: sponsor payment without payment_id, name or domain", data?.payment_id, meta?.kind);
    return json(200, { ok: true, skipped: true });
  }
  const cents = Number.isInteger(data.total_amount) ? data.total_amount : 0;
  const payment = company
    ? { kind: "company", name, domain, cents, at: event.timestamp ?? null }
    : { name, github, cents, at: event.timestamp ?? null };
  await env.SPONSORS.put(`payment:${data.payment_id}`, "", { metadata: payment });
  // KV listings lag new writes, so this payment is passed in rather than trusted to show up.
  await rebuild(env, { [`payment:${data.payment_id}`]: payment });
  return json(200, { ok: true });
};

const companyProfile = (profile) => {
  if (typeof profile?.url !== "string" || !URL.canParse(profile.url)) return null;
  const url = new URL(profile.url);
  if (url.protocol !== "https:" || url.username || url.password) return null;
  const logo = /^data:image\/svg\+xml;base64,[A-Za-z0-9+/]+={0,2}$/.test(profile.logo ?? "") ? profile.logo : null;
  return logo ? { url: url.href, logo } : { url: url.href };
};

/**
 * The wall: { people, companies }, kept under one key so a page view costs a
 * single KV read. People are one entry each (by GitHub login, else by name),
 * biggest total first. Companies are one entry each by domain, the first to
 * sponsor first, so a new one joins at the end. Built from every payment key. To
 * remove a sponsor, delete their payment keys and the "wall" key; the next
 * visit rebuilds it.
 * Optional company profiles in KV ("company-profiles") are keyed by payment
 * key. They keep a company with a custom URL separate from others on that host.
 */
const rebuild = async (env, fresh = {}) => {
  const profiles = await env.SPONSORS.get("company-profiles", "json");
  const payments = new Map(Object.entries(fresh));
  let cursor;
  do {
    const page = await env.SPONSORS.list({ prefix: "payment:", cursor });
    for (const { name, metadata } of page.keys) if (!payments.has(name)) payments.set(name, metadata);
    cursor = page.list_complete ? undefined : page.cursor;
  } while (cursor);

  // Totals add up; the name from the latest payment wins.
  const byKey = new Map();
  for (const [paymentKey, m] of payments) {
    if (!m || typeof m.name !== "string") continue;
    const company = m.kind === "company";
    if (company && !isDomain(m.domain)) continue;
    const profile = company ? companyProfile(profiles?.[paymentKey]) : null;
    const key = profile ? paymentKey : company ? `co:${m.domain}` : m.github ? `gh:${m.github.toLowerCase()}` : `name:${m.name.toLowerCase()}`;
    const seen = byKey.get(key);
    if (seen) {
      seen.cents += m.cents ?? 0;
      const at = typeof m.at === "string" ? m.at : "";
      if (at >= seen.at) Object.assign(seen, { name: m.name, at });
      if (at && (!seen.first || at < seen.first)) seen.first = at;
    } else {
      const at = typeof m.at === "string" ? m.at : "";
      byKey.set(key, { company, name: m.name, github: m.github || "", domain: m.domain || "", profile, cents: m.cents ?? 0, at, first: at });
    }
  }
  const all = [...byKey.values()];
  const wall = {
    people: all
      .filter((s) => !s.company)
      .sort((a, b) => b.cents - a.cents)
      .map(({ name, github }) => (github ? { name, github } : { name })),
    companies: all
      .filter((s) => s.company)
      .sort((a, b) => a.first.localeCompare(b.first))
      .map(({ name, domain, profile }) => ({ name, domain, ...profile })),
  };
  await env.SPONSORS.put("wall", JSON.stringify(wall));
  return wall;
};

const LIST_HEADERS = { "cache-control": "public, max-age=30" };

export const list = async (env) => {
  if (!env.SPONSORS) return json(200, { people: [], companies: [] }, LIST_HEADERS);
  const stored = await env.SPONSORS.get("wall", "json");
  // A wall saved before companies existed is a bare array; rebuild it in the new shape.
  const wall = stored && !Array.isArray(stored) ? stored : await rebuild(env);
  return json(200, wall, LIST_HEADERS);
};
