const fs = require("node:fs");

const id = process.argv[1];
const origin = "https://open.douyin.com";
const mediaHost = (host) => ["zjcdn.com", "douyinvod.com"].some((domain) =>
  host === domain || host.endsWith("." + domain));
const publicHost = (host) => mediaHost(host) ||
  ["open.douyin.com", "www.douyin.com", "lf-c-flwb.bytetos.com",
    "lf-developer-cdn.open-douyin.com"].includes(host) ||
  [".douyinstatic.com", ".byteimg.com", ".zijieapi.com"].some((suffix) => host.endsWith(suffix));

async function inspect() {
  if (!/^\d{1,24}$/.test(id)) throw new Error("invalid_id");
  let chromium;
  try {
    ({ chromium } = require(process.env.OPENCREATOR_DOUYIN_PLAYWRIGHT_PATH || "playwright"));
  } catch {
    throw new Error("browser_dependency");
  }
  const executablePath = process.env.OPENCREATOR_CHROMIUM_PATH ||
    (fs.existsSync("/usr/bin/chromium") ? "/usr/bin/chromium" : undefined);
  const options = { headless: true, chromiumSandbox: true, executablePath, timeout: 5000 };
  const proxyValue = process.env.HTTPS_PROXY || process.env.https_proxy;
  if (proxyValue) {
    const proxy = new URL(proxyValue);
    options.proxy = {
      server: proxy.origin,
      ...(proxy.username ? { username: decodeURIComponent(proxy.username) } : {}),
      ...(proxy.password ? { password: decodeURIComponent(proxy.password) } : {}),
      ...(process.env.NO_PROXY || process.env.no_proxy
        ? { bypass: process.env.NO_PROXY || process.env.no_proxy } : {}),
    };
  }
  let browser;
  try {
    browser = await chromium.launch(options);
  } catch {
    throw new Error("browser_dependency");
  }
  try {
    const context = await browser.newContext({ acceptDownloads: false, serviceWorkers: "block" });
    await context.route("**/*", (route) => {
      const url = new URL(route.request().url());
      return url.protocol === "https:" && !url.port && publicHost(url.hostname)
        ? route.continue() : route.abort();
    });
    const page = await context.newPage();
    const permission = page.waitForResponse((response) => {
      const url = new URL(response.url());
      return url.origin === origin && url.pathname === "/api/douyin/v1/open/auth/embed_video/" &&
        response.request().method() === "POST";
    }, { timeout: 15000 });
    const media = page.waitForResponse((response) => {
      const url = new URL(response.url());
      const type = response.headers()["content-type"] || "";
      return url.protocol === "https:" && mediaHost(url.hostname) && response.ok() &&
        response.request().resourceType() === "media" && type.startsWith("video/mp4");
    }, { timeout: 15000 });
    const [stream, allowed] = await Promise.all([
      media,
      permission,
      page.goto(origin + "/player/video?vid=" + id + "&autoplay=1",
        { waitUntil: "domcontentloaded", timeout: 12000 }),
    ]);
    if (!allowed.ok() || (await allowed.json()).auth_result !== true ||
        allowed.request().postDataJSON()?.item_id !== id ||
        await allowed.request().headerValue("cookie") || await stream.request().headerValue("cookie")) {
      throw new Error("public_stream_unavailable");
    }
    await page.waitForFunction(() => document.querySelector("video")?.readyState >= 1, undefined, { timeout: 4500 });
    const info = await page.evaluate(() => {
      const video = document.querySelector("video");
      const lines = document.body.innerText.split("\n").map((line) => line.trim()).filter(Boolean);
      const author = lines.findIndex((line) => line.startsWith("@"));
      return {
        title: author !== -1 ? lines[author + 1]?.slice(0, 200) : undefined,
        width: video.videoWidth,
        height: video.videoHeight,
        duration: video.duration,
        source: video.currentSrc,
      };
    });
    if (info.source !== stream.url()) throw new Error("public_stream_unavailable");
    delete info.source;
    return { url: stream.url(), ...info };
  } finally {
    await browser.close();
  }
}

inspect().then(result => process.stdout.write(JSON.stringify(result))).catch(error => {
  const code = ["browser_dependency", "invalid_id"].includes(error.message)
    ? error.message : "public_stream_unavailable";
  process.stdout.write(JSON.stringify({ code }));
  process.exitCode = 1;
});
