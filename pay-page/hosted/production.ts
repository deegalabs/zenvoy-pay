import { registry } from "../core/registry.ts";
import { startProduction } from "./start.ts";

declare const DEVELOPMENT: boolean;
const main = document.querySelector<HTMLElement>("#invoice")!;
const shops = registry(undefined, DEVELOPMENT);
if (location.pathname === "/" && !location.search) startProduction(main, location.hash, shops);

// Keep the fragment intact for reloads, including after keyboard navigation.
document.querySelector(".skip")!.addEventListener("click", event => {
  event.preventDefault();
  main.focus();
});
window.addEventListener("hashchange", () => location.reload());
