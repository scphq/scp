import { build, shell } from "./build";

/** serves the built app on the mock source, every path to the shell, for dev, screenshots and the e2e run */
export async function serve(port = 0): Promise<{ url: string; stop(): void }> {
  const { files, manifest } = await build();
  const html = shell({ files: manifest, source: "mock" });
  const server = Bun.serve({
    port,
    hostname: "127.0.0.1",
    fetch(req) {
      const name = new URL(req.url).pathname.slice(1);
      const file = files[name];
      if (file !== undefined)
        return new Response(file, { headers: { "content-type": `${name.endsWith(".css") ? "text/css" : "text/javascript"}; charset=utf-8` } });
      return new Response(html, { headers: { "content-type": "text/html; charset=utf-8" } });
    },
  });
  return { url: `http://127.0.0.1:${server.port}`, stop: () => server.stop(true) };
}
