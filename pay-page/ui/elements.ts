export type Child = string | Node;

export function el<K extends keyof HTMLElementTagNameMap>(
  tag: K, className = "", ...children: Child[]
): HTMLElementTagNameMap[K] {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (children.length === 1 && typeof children[0] === "string") node.textContent = children[0];
  else node.append(...children);
  return node;
}

export const div = (classes: string, ...children: Child[]) => el("div", classes, ...children);
export const p = (text: string, classes = "") => el("p", classes, text);

export function button(text: string, action: () => void, look: "primary" | "secondary" | "quiet" = "secondary") {
  const node = el("button", look, text);
  node.type = "button";
  node.addEventListener("click", action);
  return node;
}

const paths = {
  file: "M5 2h9l5 5v15H5zM14 2v6h5M9 12h6m-6 4h5",
  clock: "M12 2a10 10 0 1 1 0 20 10 10 0 0 1 0-20M12 6v6l4 2",
  warning: "M10.4 4a1.85 1.85 0 0 1 3.2 0l8.1 14a1.85 1.85 0 0 1-1.6 2.8H3.9A1.85 1.85 0 0 1 2.3 18zM12 9v4.5M12 17h.01",
  check: "m4 12 5 5L20 6",
  external: "M6 18 18 6M7 6h11v11",
  chevron: "m6 9 6 6 6-6",
  pending: "M21 12a9 9 0 1 1-9-9m4 1 .5.2M20 7l.3.5",
  circle: "M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18",
  wallet: "M19 8V4H6a3 3 0 0 0-3 3v11a2 2 0 0 0 2 2h16V8H6a2 2 0 0 1-2-2m17 6h-5v4h5",
};
type Icon = keyof typeof paths;

export function icon(name: Icon, size = 16) {
  const ns = "http://www.w3.org/2000/svg";
  const node = document.createElementNS(ns, "svg");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", paths[name]);
  node.append(path);
  for (const [key, value] of Object.entries({
    width: size, height: size, viewBox: "0 0 24 24", fill: "none", stroke: "currentColor",
    "stroke-width": 2, "stroke-linecap": "round", "stroke-linejoin": "round", "aria-hidden": true,
  })) node.setAttribute(key, String(value));
  return node;
}

export const controlIcon = (name: Icon) => icon(name, 18);

export function notice(text: string) {
  return div("notice small", icon("warning", 20), p(text));
}

export function disclosure(title: string, ...children: Child[]) {
  return el("details", "", el("summary", "", title, controlIcon("chevron")), div("stack compact", ...children));
}

export function contact(email?: string) {
  return p(email ? "Contact the shop at " + email + "." : "Contact the shop for help.", "small");
}
