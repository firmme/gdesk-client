const OWNER = "firmme";
const API = "https://api.github.com";
const GITHUB = "https://github.com";
const CDN = new Set(["release-assets.githubusercontent.com", "objects.githubusercontent.com", "github-releases.githubusercontent.com"]);
const PART = /^[A-Za-z0-9][A-Za-z0-9._+-]{0,179}$/;
function normalized(path) {
  try {
    const p = path.split("/").slice(1).map(decodeURIComponent);
    return p.every(x => PART.test(x) && x !== "." && x !== "..") ? p : null;
  } catch { return null; }
}
function target(url) {
  if (url.search || url.hash) return null;
  const p = normalized(url.pathname);
  if (!p) return null;
  if (p.length === 5 && p[0] === "repos" && p[1].toLowerCase() === OWNER && p[3] === "releases" && p[4] === "latest") {
    return { kind: "api", repo: p[2], url: `${API}/repos/${OWNER}/${encodeURIComponent(p[2])}/releases/latest` };
  }
  if (p.length === 6 && p[0].toLowerCase() === OWNER && p[2] === "releases" && p[3] === "download") {
    return { kind: "asset", repo: p[1], url: `${GITHUB}/${OWNER}/${p.slice(1).map(encodeURIComponent).join("/")}` };
  }
  return null;
}
function allowedRedirect(to, route) {
  if (to.protocol !== "https:" || to.username || to.password || to.port) return false;
  if (route.kind !== "asset") return false;
  if (CDN.has(to.hostname)) return true;
  if (to.hostname !== "github.com") return false;
  const t = target(to);
  return t && t.kind === "asset" && t.repo.toLowerCase() === route.repo.toLowerCase();
}
function error(status, text) { return new Response(text, {status, headers: {"content-type":"text/plain; charset=utf-8", "cache-control":"no-store"}}); }
export async function handle(request, upstream = fetch) {
  if (request.method !== "GET" && request.method !== "HEAD") return error(405, "GET or HEAD only");
  const route = target(new URL(request.url));
  if (!route) return error(403, "Only public firmme release metadata and downloads are allowed");
  const headers = new Headers({"user-agent":"firmme-release-mirror/1.0", "accept":route.kind === "api" ? "application/vnd.github+json" : "application/octet-stream", "accept-encoding":"identity"});
  if (route.kind === "api") headers.set("x-github-api-version", "2022-11-28");
  for (const name of ["range", "if-range", "if-none-match", "if-modified-since"]) {
    const value = request.headers.get(name);
    if (value && value.length <= 512 && (name !== "range" || (route.kind === "asset" && /^bytes=(?:\d+-\d*|-\d+)$/.test(value)))) headers.set(name, value);
  }
  let url = new URL(route.url);
  try {
    for (let i = 0; i <= 5; ++i) {
      const response = await upstream(url.toString(), {method:request.method, headers, redirect:"manual", ...(route.kind === "api" ? {cf:{cacheEverything:true,cacheTtlByStatus:{"200-299":60,"400-599":0}}} : {})});
      if ([301,302,303,307,308].includes(response.status)) {
        const location = response.headers.get("location");
        if (!location) return error(502,"Missing upstream redirect");
        const next = new URL(location, url);
        if (!allowedRedirect(next, route)) return error(502,"Upstream redirect rejected");
        if (response.body) await response.body.cancel();
        url = next;
        continue;
      }
      const out = new Headers();
      for (const key of ["content-type","content-length","content-range","accept-ranges","content-disposition","etag","last-modified","content-encoding","retry-after"]) {
        const val = response.headers.get(key); if (val !== null) out.set(key,val);
      }
      // Never forward Location, cookies, authentication or upstream CORS headers.
      out.set("x-content-type-options","nosniff");
      out.set("cache-control", response.ok ? (route.kind === "api" ? "public, max-age=60" : "public, max-age=3600") : "no-store");
      return new Response(request.method === "HEAD" || [204,304].includes(response.status) ? null : response.body, {status:response.status, headers:out});
    }
    return error(502,"Too many upstream redirects");
  } catch { return error(502,"GitHub upstream temporarily unavailable"); }
}
export default { fetch(request) { return handle(request); } };