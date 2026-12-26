import { build } from "esbuild";
import { mkdir, readFile, writeFile, copyFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { registry } from "./core/registry.ts";

export async function buildPage(name, shops) {
  const html = await readFile("hosted/" + name, "utf8");
  const origins = new Set(Array.from(shops.values(), shop => shop.origin));
  const connect = name !== "demo.html" && origins.size ? [...origins].join(" ") : "'none'";
  return html.replace("default-src 'none'", "default-src 'none'; connect-src " + connect);
}

export function bundles(development = false, plugins = []) {
  return build({
    entryPoints: ["hosted/main.ts", "hosted/production.ts"], bundle: true, minifyWhitespace: true,
    define: { DEVELOPMENT: String(development) }, format: "esm", target: "es2022",
    plugins, outdir: "dist/assets", write: false, metafile: true,
  });
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const development = process.argv.includes("--development");
  const shops = registry(undefined, development);
  const { outputFiles } = await bundles(development);
  await mkdir("dist/assets", { recursive: true });
  for (const file of outputFiles) {
    await writeFile(file.path, file.contents);
    console.log(file.path, file.contents.length, "bytes");
  }
  for (const name of ["index.html", "production.html", "demo.html"]) {
    await writeFile("dist/" + name, await buildPage(name, shops));
  }
  for (const name of ["checkout.css", "icon.svg"]) await copyFile("hosted/" + name, "dist/" + name);
}
