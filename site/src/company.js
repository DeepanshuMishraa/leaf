// Company sponsors. A company pays once, a fixed price, and its icon and name
// go under the install command and in the Companies section of the homepage,
// linked to its site. sponsor.js charges the price, sponsors.js lists the
// company, favicon.js serves its icon.

/** The one company price, in cents. The /sponsor page shows the same amount. */
export const COMPANY_CENTS = 2900;

const DOMAIN = /^(?=.{1,253}$)(?:[a-z\d](?:[a-z\d-]{0,61}[a-z\d])?\.)+[a-z]{2,63}$/;

/** A lowercase public hostname such as "acme.com". IPs and single labels don't pass. */
export const isDomain = (s) => typeof s === "string" && DOMAIN.test(s);

/**
 * The domain of a website as typed: "Acme.com/about" and "https://www.acme.com"
 * both give "acme.com". Null when it isn't a public http(s) address.
 */
export const domainOf = (website) => {
  if (typeof website !== "string") return null;
  const raw = website.trim();
  let url;
  try {
    url = new URL(/^[a-z][a-z\d+.-]*:\/\//i.test(raw) ? raw : `https://${raw}`);
  } catch {
    return null;
  }
  if (url.protocol !== "https:" && url.protocol !== "http:") return null;
  const host = url.hostname.toLowerCase().replace(/^www\./, "");
  return isDomain(host) ? host : null;
};
