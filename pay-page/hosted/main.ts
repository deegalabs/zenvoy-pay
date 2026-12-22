import "../ui/checkout.ts";
import type { ZenvoyCheckout } from "../ui/checkout.ts";
import { startDemo } from "./demo.ts";

const checkout = document.querySelector<ZenvoyCheckout>("zenvoy-checkout")!;
startDemo(checkout, new URLSearchParams(location.search));
