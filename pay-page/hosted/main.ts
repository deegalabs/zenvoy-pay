import "../ui/checkout.ts";
import type { ZenvoyCheckout } from "../ui/checkout.ts";
import { demoOptions } from "./demo.ts";

const checkout = document.querySelector<ZenvoyCheckout>("zenvoy-checkout")!;
checkout.start(demoOptions(new URLSearchParams(location.search)));
