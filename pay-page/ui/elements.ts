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
export const label = (text: string, classes = "") => el("span", "label " + classes, text);

export function button(text: string, action: () => void, classes = "btn") {
  const node = el("button", classes, text);
  node.type = "button";
  node.addEventListener("click", action);
  return node;
}

const paths = {
  network: "M4 4h6v6H4zM14 14h6v6h-6zM10 7h7v7M7 10v7h7",
  file: "M5 2h9l5 5v15H5zM14 2v6h5M9 12h6m-6 4h5",
  zec: "M5 6h13L6 18h13M12 2v4m0 12v4",
  coin: "M12 2a10 10 0 1 1 0 20 10 10 0 0 1 0-20M8.5 8h7l-7 8h7M12 6v2m0 8v2",
  clock: "M12 2a10 10 0 1 1 0 20 10 10 0 0 1 0-20M12 6v6l4 2",
  warning: "M10.4 4a1.85 1.85 0 0 1 3.2 0l8.1 14a1.85 1.85 0 0 1-1.6 2.8H3.9A1.85 1.85 0 0 1 2.3 18zM12 9v4.5M12 17h.01",
  check: "m4 12 5 5L20 6",
  settled: "M12 2a10 10 0 1 1 0 20 10 10 0 0 1 0-20M7.5 12l3 3 6-6",
  refresh: "M3 5v6h6m12 8v-6h-6M3 11a9 9 0 0 1 16-5m2 7a9 9 0 0 1-16 5",
  code: "m7 7-5 5 5 5M17 7l5 5-5 5M14 4l-4 16",
  qr: "M3 3h6v6H3zM15 3h6v6h-6zM3 15h6v6H3zM15 15h2v3h4v3m-7-1v1m7-7v1",
  right: "M4 12h16m-7-7 7 7-7 7",
  external: "M6 18 18 6M7 6h11v11",
  pending: "M21 12a9 9 0 1 1-9-9m4 1 .5.2M20 7l.3.5",
  circle: "M12 3a9 9 0 1 1 0 18 9 9 0 0 1 0-18",
  merchant: "M3 10l2-7h14l2 7a3 3 0 0 1-6 0 3 3 0 0 1-6 0 3 3 0 0 1-6 0zm2 3v8h14v-8m-9 8v-5h4v5",
  refused: "M8 2h8l6 6v8l-6 6H8l-6-6V8zM8.5 8.5l7 7m0-7-7 7",
  confirmed: "M12 2c3 2 5 3 9 3v6c0 5-4 9-9 11-5-2-9-6-9-11V5c4 0 6-1 9-3Zm-4 9 3 3 5-5",
  settling: "M3 7h17m-5-5 5 5-5 5M21 17H4m5-5-5 5 5 5",
  wallet: "M19 8V4H6a3 3 0 0 0-3 3v11a2 2 0 0 0 2 2h16V8H6a2 2 0 0 1-2-2m17 6h-5v4h5",
  empty: "M3 13 7 4h10l4 9v7H3zM3 13h5l2 3h4l2-3h5",
  offline: "M2 2l20 20M8 5a17 17 0 0 1 14 3m-20 0 2-1m1 5a11 11 0 0 1 4-2m5 0 5 2M8 16q4-3 8 0m-4 4h.01",
};
export type Icon = keyof typeof paths;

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

export const tag = (text: string, name: Icon, style = "") =>
  el("span", "tag " + style, icon(name), text);

export function notice(text: string, name: Icon = "warning") {
  return div("notice small", icon(name, 20), p(text));
}

export function openDialog(title: string, content: Child[], close: string, container: HTMLElement = document.body) {
  const heading = el("h2", "", title);
  heading.id = "dialog-heading";
  heading.tabIndex = -1;
  heading.autofocus = true;
  const dialog = el("dialog", "", div("stack", tag("Testnet", "network"), heading, ...content,
    button(close, () => dialog.close())));
  dialog.setAttribute("aria-labelledby", heading.id);
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  container.append(dialog);
  dialog.showModal();
  return dialog;
}
