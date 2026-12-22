export interface Matrix {
  getModuleCount(): number;
  isDark(row: number, column: number): boolean;
}
export type Encoder = (uri: string) => Matrix | Promise<Matrix>;

export const encodeQr: Encoder = async uri => {
  const { default: qrcode } = await import("qrcode-generator");
  const matrix = qrcode(0, "M");
  matrix.addData(uri, "Byte");
  matrix.make();
  return matrix;
};

// Render only geometry from the encoder. Include the four-module quiet zone.
export async function qrPath(href: string, encode: Encoder = encodeQr) {
  const matrix = await encode(href);
  const count = matrix.getModuleCount();
  let path = "";
  for (let row = 0; row < count; row++) {
    for (let col = 0; col < count; col++) {
      if (matrix.isDark(row, col)) path += `M${col + 4} ${row + 4}h1v1h-1z`;
    }
  }
  return { path, size: count + 8 };
}

export async function renderQr(link: HTMLAnchorElement, encode: Encoder) {
  const { path, size } = await qrPath(link.href, encode);
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  const modules = document.createElementNS(svg.namespaceURI, "path");
  modules.setAttribute("d", path);
  svg.append(modules);
  svg.setAttribute("viewBox", `0 0 ${size} ${size}`);
  svg.setAttribute("shape-rendering", "crispEdges");
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", "Testnet ZIP-321 payment request. The invoice lists the address, amount and memo.");
  return svg;
}
