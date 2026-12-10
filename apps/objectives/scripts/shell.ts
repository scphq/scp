/** the HTML shell of the objectives app, with no Bun or Node imports so the relay Worker can render it */

const attr = (v: string) => v.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;");

export interface ShellOptions {
  /** the content-hashed names of the entry script and the stylesheet, from the build's manifest */
  files: { js: string; css: string };
  /** where the assets are served from */
  assets?: string;
  base?: string;
  source?: "http" | "mock";
  events?: string;
  csrf?: string;
  /** where the page reads its CSRF token when the shell is static, the self-host dashboard's session route */
  session?: string;
  /** the org handle, for a relay that hosts many */
  org?: string;
  /** another implementation's origin and prefix for the SPEC 1.2 routes */
  api?: string;
  /** where a signed-out browser goes */
  signIn?: string;
  /** a URL that answers the app's config as JSON, bearer credential included */
  config?: string;
}

/** the page every app route serves; configuration rides on <html> data attributes so no inline script is needed */
export function shell(o: ShellOptions): string {
  const assets = o.assets ?? "";
  const data = [
    ["base", o.base ?? ""],
    ["source", o.source ?? "http"],
    ["events", o.events ?? ""],
    ["csrf", o.csrf ?? ""],
    ["session", o.session ?? ""],
    ["org", o.org ?? ""],
    ["api", o.api ?? ""],
    ["sign-in", o.signIn ?? ""],
    ["config", o.config ?? ""],
  ]
    .filter(([, v]) => v)
    .map(([k, v]) => ` data-${k}="${attr(v!)}"`)
    .join("");
  return `<!doctype html>
<html lang="en"${data}>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="referrer" content="same-origin">
<title>Objectives | scp</title>
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link rel="stylesheet" href="https://fonts.googleapis.com/css2?family=Geist:wght@400;500;600&family=Geist+Mono:wght@400;500&display=swap">
<link rel="stylesheet" href="${assets}/${attr(o.files.css)}">
<script type="module" src="${assets}/${attr(o.files.js)}"></script>
</head>
<body><div id="root"></div></body>
</html>
`;
}

/** a content-hashed app file name: the entry, the stylesheet or a chunk */
export const APP_FILE = /^(objectives\.[a-z0-9]+\.(?:js|css)|chunk-[a-z0-9]+\.js)$/;
