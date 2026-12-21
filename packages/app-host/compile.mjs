// Also shipped in the download so the owner can rebuild without APAS.
import { build, transform } from "esbuild";
import { createHash } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { resolve } from "node:path";

// The bundler only ever resolves the fixed template. User TSX goes through
// transform() in isolation, with no plugin, filesystem resolver or tsconfig.
const bootstrap = `
import * as React from "react";
import { createRoot } from "react-dom/client";
import * as jsx from "react/jsx-runtime";
const allowed = new Map([["react",React],["react/jsx-runtime",jsx]]);
function loadApp() {
  const module = { exports:{} };
  function load(name) {
    if (!allowed.has(name)) throw new Error("Unsupported import. Use only React.");
    return allowed.get(name);
  }
  __APAS_COMPONENT__(load, module, module.exports);
  return module.exports.default;
}
function mount(event) {
  if (event.source !== parent || event.data?.type !== "apas:mount" || !event.ports[0]) return;
  window.removeEventListener("message",mount);
  const port = event.ports[0];
  const root = createRoot(document.getElementById("app"));
  const App = loadApp();
  function Container() {
    const [data,setData] = React.useState(event.data.data);
    const save = React.useCallback((value) => {
      if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("save expects a JSON object");
      const copy = JSON.parse(JSON.stringify(value));
      setData(copy);
      port.postMessage({type:"save",data:copy});
    }, []);
    return React.createElement(App, {data,save});
  }
  root.render(React.createElement(Container));
}
window.addEventListener("message",mount);
document.addEventListener("click", event => {
  if (event.target.closest?.("a[href]")) event.preventDefault();
},true);
`;

let trustedBundle;
async function runtime() {
  // Compile a static marker first. No user string is parsed during this build.
  const result = await build({
    stdin: { contents: bootstrap, resolveDir: fileURLToPath(new URL(".", import.meta.url)) },
    platform: "browser",
    target: "es2020",
    write: false,
    bundle: true,
    format: "iife",
    minify: true,
    legalComments: "inline",
    define: { "process.env.NODE_ENV": '"production"' },
  });
  const code = result.outputFiles[0].text;
  if (code.split("__APAS_COMPONENT__").length !== 2) throw new Error("Template is missing its component slot");
  return code;
}

export async function compile({ tsx, css }) {
  const result = await transform(tsx, {
    loader: "tsx",
    sourcefile: "App.tsx",
    format: "cjs",
    target: "es2020",
    jsx: "automatic",
    legalComments: "none",
    sourcemap: false,
    tsconfigRaw: {},
  });
  const template = await (trustedBundle ??= runtime());
  // Use a function for the replacement so $&, $' etc. in generated code stay literal.
  const js =
    template.replace("__APAS_COMPONENT__", () => "(function(require,module,exports){\n" + result.code + "\n})") +
    "\ndocument.getElementById('theme').textContent=" +
    JSON.stringify(css).replaceAll("<", "\\u003c") +
    ";";
  const hash = createHash("sha256").update(js).digest("base64");
  const component = `<!doctype html><html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'sha256-${hash}'; style-src 'unsafe-inline'; img-src data:; font-src data:; form-action 'none'; base-uri 'none'; object-src 'none'; connect-src 'none'">
<meta name="referrer" content="no-referrer"><meta name="viewport" content="width=device-width,initial-scale=1">
<style>*{box-sizing:border-box}body{margin:0;font:16px system-ui,sans-serif}button,input,textarea,select{font:inherit}button{cursor:pointer}</style>
<style id="theme"></style></head><body><div id="app"></div><script>${js}</script></body></html>`;
  // A frame's own CSP restricts fetches, but cannot stop it navigating its
  // own window. Apply frame-src from a second, trusted parent. Only srcdoc
  // is required. Pass the port directly to the component exactly once.
  const escaped = component
    .replaceAll("&", "&amp;")
    .replaceAll('"', "&quot;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;");
  return `<!doctype html><html><head><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-src 'none'; img-src data:; font-src data:; form-action 'none'; base-uri 'none'">
<meta name="referrer" content="no-referrer">
<style>body,iframe{display:block;width:100vw;height:100vh;border:0;margin:0}</style>
</head><body><iframe title="App content" sandbox="allow-scripts allow-forms" referrerpolicy="no-referrer" srcdoc="${escaped}"></iframe>
<script>
function mount(event) {
  if(event.source !== parent || event.data?.type !== "apas:mount" || !event.ports[0]) return;
  window.removeEventListener("message",mount);
  document.querySelector("iframe").contentWindow.postMessage(event.data,"*",[event.ports[0]]);
}
window.addEventListener("message",mount);
</script></body></html>`;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [tsx, css] = await Promise.all(
    ["App.tsx", "styles.css"].map((name) => readFile(new URL(name, import.meta.url), "utf8")),
  );
  await writeFile(new URL("app.html", import.meta.url), await compile({ tsx, css }));
}
