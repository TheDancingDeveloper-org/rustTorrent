// Fails if any text file in dist references an asset that does not exist.
import fs from "fs";
import path from "path";

const TEXT = new Set([".js", ".css", ".html", ".json", ".svg"]);
const REF =
  /["'(]((?:\.\/|\.\.\/|\/)?(?:assets\/)?[\w.\-]+\.(?:js|css|svg|woff2?|png|jpe?g|ico|webp))["')]/g;

/**
 * @param {string} dir
 * @returns {string[]}
 */
function walk(dir) {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
    const p = path.join(dir, e.name);
    return e.isDirectory() ? walk(p) : [p];
  });
}

/**
 * @param {string} root
 * @returns {string[]}
 */
export function checkDist(root) {
  /** @type {string[]} */
  const missing = [];
  for (const file of walk(root)) {
    if (!TEXT.has(path.extname(file))) continue;
    const text = fs.readFileSync(file, "utf-8");
    for (const m of text.matchAll(REF)) {
      const ref = m[1];
      // Only relative paths and assets/ paths are asset references; bare
      // names such as "index.js" in code are not.
      let target;
      if (ref.startsWith("./") || ref.startsWith("../")) {
        target = path.resolve(path.dirname(file), ref);
      } else if (ref.startsWith("/assets/") || ref.startsWith("assets/")) {
        target = path.resolve(root, ref.replace(/^\//, ""));
      } else {
        continue;
      }
      if (!fs.existsSync(target)) {
        missing.push(`${path.relative(root, file)} -> ${ref}`);
      }
    }
  }
  missing.push(...checkIndexHtml(root));
  return missing;
}

/**
 * index.html is served under /web/, so every src/href must be relative to the
 * page and resolve to a file in dist. Absolute paths ("/assets/x.js") and
 * URLs with a scheme or host resolve against the server root and 404.
 * @param {string} root
 * @returns {string[]}
 */
export function checkIndexHtml(root) {
  const index = path.join(root, "index.html");
  if (!fs.existsSync(index)) return ["index.html: missing"];
  const html = fs.readFileSync(index, "utf-8");
  /** @type {string[]} */
  const bad = [];
  for (const m of html.matchAll(/\b(?:src|href)\s*=\s*["']([^"']*)["']/gi)) {
    const ref = m[1];
    if (ref.startsWith("#") || ref.startsWith("data:")) continue;
    if (ref.startsWith("/") || /^[a-z][a-z0-9+.-]*:/i.test(ref)) {
      bad.push(`index.html -> ${ref} (not relative to the page)`);
      continue;
    }
    const target = path.resolve(root, ref.split(/[?#]/)[0]);
    if (!fs.existsSync(target)) bad.push(`index.html -> ${ref} (missing)`);
  }
  return bad;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const missing = checkDist(path.resolve(process.argv[2] ?? "dist"));
  if (missing.length) {
    console.error("dist references missing assets:\n" + missing.join("\n"));
    process.exit(1);
  }
  console.log("check-dist: all asset references resolve");
}
