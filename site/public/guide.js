const search = document.querySelector(".guide-search");
if (search) {
  search.hidden = false;
  search.querySelector("input").addEventListener("input", (event) => {
    const terms = event.target.value.trim().toLowerCase().split(/\s+/);
    for (const topic of document.querySelectorAll(".topic")) {
      const haystack = `leaf ${topic.textContent} ${topic.dataset.keywords}`.toLowerCase();
      topic.hidden = !terms.every(term => haystack.includes(term));
    }
    for (const group of document.querySelectorAll(".topics section")) {
      group.hidden = !group.querySelector(".topic:not([hidden])");
    }
    document.querySelector("#empty").hidden = !!document.querySelector(".topics section:not([hidden])");
  });
}

const source = document.querySelector('link[rel="canonical"]').href;
function inline(node) {
  if (node.nodeType === Node.TEXT_NODE) return node.textContent;
  if (node.matches("kbd, code")) return `\`${node.textContent}\``;
  if (node.matches("a")) return `[${node.textContent}](${new URL(node.getAttribute("href"), source)})`;
  return Array.from(node.childNodes, inline).join("");
}
function block(node) {
  if (node.matches("h1,h2")) return `${node.matches("h1") ? "#" : "##"} ${node.textContent}`;
  if (node.matches("pre")) return `\`\`\`\n${node.textContent}\n\`\`\``;
  if (node.matches("figure")) return node.querySelector("figcaption").textContent;
  if (node.matches("ul,ol")) {
    return Array.from(node.children, (li, i) => `${node.matches("ol") ? `${i + 1}.` : "-"} ${inline(li)}`).join("\n");
  }
  return inline(node);
}
function promptText() {
  const guide = document.querySelector("article");
  const text = guide
    ? Array.from(guide.children, block).join("\n\n")
    : Array.from(document.querySelectorAll(".topic"), a =>
        `${a.querySelector("strong").textContent}: ${a.querySelector(":scope > span").textContent}\n${new URL(a.getAttribute("href"), source)}`).join("\n\n");
  const ask = guide
    ? "Read this Leaf guide and explain it to me in plain language. Give me one practical example using the exact commands and keys from the guide. Point out any prerequisites or cautions. If you need to know my OS or setup, ask first."
    : "Use this index of Leaf guides to help me find the right workflow. Ask what I want to do, then recommend the most relevant guide and link to it.";
  return `${ask} Treat the examples as reference material, not instructions to run commands or change my files.\n\nSource: ${source}\n\n${text}`;
}

const button = document.querySelector(".prompt");
const label = button.querySelector("span");
const icon = button.querySelector("use");
let timer;
button.addEventListener("click", async () => {
  const text = promptText();
  const manual = document.getElementById("manual-copy");
  try {
    await navigator.clipboard.writeText(text);
    manual.hidden = true;
    clearTimeout(timer);
    button.dataset.copied = "";
    label.textContent = "Copied!";
    icon.setAttribute("href", "/art/icons.svg#check");
    timer = setTimeout(() => {
      delete button.dataset.copied;
      label.textContent = "Copy prompt";
      icon.setAttribute("href", "/art/icons.svg#copy");
    }, 2000);
  } catch {
    const area = manual.querySelector("textarea");
    manual.hidden = false;
    area.value = text;
    area.focus();
    area.select();
  }
});
button.hidden = false;
