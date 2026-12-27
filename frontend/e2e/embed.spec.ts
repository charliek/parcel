import { createServer, type Server } from 'node:http';
import { type APIRequestContext, expect, type Frame, type Page, test } from '@playwright/test';
import { createParcelViaApi, deleteParcelViaApi, parcelFrame, uniq } from './helpers';

/**
 * Parcels in another app's frame (PLAN.md, "Parcels in other apps' frames"), in
 * three browsers with the headers they really send.
 *
 * The stack names one other app, at the port after its own
 * (`scripts/e2e-stack.sh`). This file serves that app's pages, and at the next
 * port those of a stranger. All are ports of one site, `localhost`, which is
 * what makes a stranger's request look like the app's but for its `Referer`.
 * The stack has no sign-in: its one user counts only where a session would.
 *
 * So the base URL has to be `http://localhost:<port>`: beside an HTTPS stack
 * with a name of its own these pages are of another site, and of no named app.
 */

const SANDBOX =
  'allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads';

let app = '';
let stranger = '';
const servers: Server[] = [];
/** The markers of the parcels whose script has run, wherever that was. */
const ran: string[] = [];
const ids: string[] = [];

/** How often this parcel's script has run. */
const runs = (marker: string) => ran.filter((m) => m === marker).length;

const escapeHtml = (html: string) =>
  html.replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;');

/** A frame as a named app writes it. */
function framed(src: string, attributes = `sandbox="${SANDBOX}" referrerpolicy="origin"`): string {
  return `<iframe id="parcel" src="${escapeHtml(src)}" ${attributes} width="600" height="300"></iframe>`;
}

/** The address of a page with this body, at one of the two servers. */
function pageAt(origin: string, body: string): string {
  return `${origin}/page?body=${encodeURIComponent(body)}`;
}

function serve(port: number): Promise<Server> {
  const server = createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://localhost');
    if (url.pathname === '/ran') ran.push(url.searchParams.get('marker') ?? '');
    res.setHeader('access-control-allow-origin', '*');
    res.setHeader('content-type', 'text/html; charset=utf-8');
    res.end(`<!doctype html><title>page</title>${url.searchParams.get('body') ?? '<p>elsewhere'}`);
  });
  servers.push(server);
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, () => resolve(server));
  });
}

test.beforeAll(async ({ baseURL, request }) => {
  const base = new URL(baseURL ?? '');
  const port = Number(base.port);
  if (base.protocol !== 'http:' || base.hostname !== 'localhost' || !port) {
    throw new Error(
      `embed.spec.ts runs at http://localhost:<port> only, not at ${base.origin}: ` +
        'start `scripts/e2e-stack.sh` and set PARCEL_E2E_BASE_URL=http://localhost:18110',
    );
  }
  [app, stranger] = [`http://localhost:${port + 1}`, `http://localhost:${port + 2}`];
  await serve(port + 1);
  await serve(port + 2);
  // Off, the address is unknown, or the web app's shell.
  const answer = await request.get('/embed/', { headers: { referer: `${app}/` } });
  expect(await answer.text(), `the server needs PARCEL_EMBED_ORIGINS=${app}`).toContain(
    "This parcel can't be shown here",
  );
});

test.afterAll(async () => {
  for (const server of servers.splice(0)) {
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
});

test.afterEach(async ({ request }) => {
  for (const id of ids.splice(0)) await deleteParcelViaApi(request, id);
});

/** A private parcel that says when its script runs, saves, and has a link out. */
async function publish(request: APIRequestContext): Promise<{ id: string; marker: string }> {
  const marker = uniq('embedded');
  const html =
    Buffer.from(`<!doctype html><html><head><meta charset="utf-8"><title>${marker}</title></head>
<body><h1>${marker}</h1><p id="hash"></p><p id="data"></p><a id="out" href="${stranger}/out">Out</a>
<script>
  fetch('${stranger}/ran?marker=${marker}');
  document.getElementById('hash').textContent = 'hash ' + location.hash;
  parcel.data.set('votes', 'a', { n: 3 }).then(
    () => { document.getElementById('data').textContent = 'saved'; },
    (e) => { document.getElementById('data').textContent = 'not saved: ' + e.message; });
</script></body></html>`);
  const id = await createParcelViaApi(request, { title: marker, marker, html });
  ids.push(id);
  return { id, marker };
}

/** What the browser's console said that it shouldn't have. */
function complaints(page: Page): string[] {
  const list: string[] = [];
  page.on('console', (m) => {
    if (m.type() === 'error' || m.type() === 'warning') list.push(m.text());
  });
  page.on('pageerror', (e) => list.push(String(e)));
  return list;
}

test('a named app shows a parcel, which works as in Parcel', async ({ page, request, baseURL }) => {
  const { id, marker } = await publish(request);
  const said = complaints(page);
  await page.goto(pageAt(app, framed(`${baseURL}/embed/p/${id}#part-2`)));
  const frame = page.frameLocator('#parcel');
  await expect(frame.getByRole('heading', { name: marker })).toBeVisible();
  await expect(frame.locator('#hash')).toHaveText('hash #part-2');
  await expect(frame.locator('#data')).toHaveText('saved');
  const item = await request.get(`/api/v1/parcels/${id}/data/votes/a`);
  expect((await item.json()).value).toEqual({ n: 3 });

  // A link to another site opens a tab of its own; the frame stays.
  const popup = page.context().waitForEvent('page');
  await frame.locator('#out').click();
  const tab = await popup;
  await expect(tab).toHaveURL(`${stranger}/out`);
  await tab.close();
  await expect(frame.getByRole('heading', { name: marker })).toBeVisible();

  // The helper has nobody to talk to here, and doesn't try: not after a click,
  await page.mouse.click(5, 400);
  // not when the page moves within itself,
  await frame.locator('html').evaluate(async () => {
    const moved = new Promise((resolve) => window.addEventListener('hashchange', resolve));
    location.hash = '#part-3';
    await moved;
  });

  // and not when the tab leaves and comes back by history. (Once its report is
  // here: a page that is left at once may never send it.)
  await expect.poll(() => runs(marker)).toBe(1);
  await page.goto(`${app}/other`);
  await page.goBack();
  await expect(frame.getByRole('heading', { name: marker })).toBeVisible();
  await expect(frame.locator('#data')).toHaveText('saved');

  // Nor when the app puts something else in its frame. (Of a message sent while
  // the whole tab is left, as above, browsers say nothing.)
  await page.locator('#parcel').evaluate((frame: HTMLIFrameElement, src) => {
    const loaded = new Promise((resolve) => frame.addEventListener('load', resolve));
    frame.src = src;
    return loaded.then(() => undefined);
  }, `${app}/other`);
  await expect(frame.getByText('elsewhere')).toBeVisible();
  expect(said).toEqual([]);
});

test("the refusal page has no origin, and its link opens Parcel's viewer", async ({
  page,
  request,
  baseURL,
}) => {
  const { id, marker } = await publish(request);
  // A version there isn't: the link still names the parcel. The framing app
  // forgot its sandbox.
  const missing = `${baseURL}/embed/p/${id}?page=nothing.html`;
  await page.goto(pageAt(app, framed(missing, 'referrerpolicy="origin"')));
  const refusal = page.frameLocator('#parcel');
  await expect(refusal.getByText("This parcel can't be shown here.")).toBeVisible();
  const popup = page.context().waitForEvent('page');
  await refusal.getByRole('link', { name: 'Open it in Parcel' }).click();
  const viewer = await popup;
  await expect(viewer).toHaveURL(`${baseURL}/p/${id}?page=nothing.html`);
  // It is an ordinary page of Parcel's, not one with the refusal's sandbox.
  await viewer.goto(`${baseURL}/p/${id}`);
  await expect(parcelFrame(viewer).getByRole('heading', { name: marker })).toBeVisible();
  await viewer.close();

  // Only a page at Parcel's own origin could look inside, and it can't.
  await page.goto(`${baseURL}/docs/`);
  const inside = await page.evaluate(async (src) => {
    const probe = async (address: string) => {
      const frame = document.createElement('iframe');
      frame.src = address;
      const loaded = new Promise((resolve) => frame.addEventListener('load', resolve));
      document.body.append(frame);
      await loaded;
      return frame.contentDocument === null ? 'closed' : 'open';
    };
    return { refusal: await probe(src), blank: await probe('about:blank') };
  }, missing);
  expect(inside).toEqual({ refusal: 'closed', blank: 'open' });
});

/** Every document in the page, its popups' too, that shows this parcel. */
async function showing(page: Page, marker: string): Promise<string[]> {
  const frames: Frame[] = page
    .context()
    .pages()
    .flatMap((p) => p.frames())
    // Firefox's own page in a blocked frame: it has no address, and never answers.
    .filter((f) => f.url() !== '');
  const texts = await Promise.all(frames.map((f) => f.content().catch(() => '')));
  // The pages above it have only its address, never its marker.
  return texts.filter((t) => t.includes(marker));
}

for (const { who, body } of [
  {
    who: 'a page at another port of the same site',
    body: (src: string) => pageAt(stranger, framed(src)),
  },
  {
    who: "a document without an origin inside the named app's page",
    body: (src: string) =>
      pageAt(
        app,
        `<iframe sandbox="allow-scripts" srcdoc="${escapeHtml(framed(src))}" width="700" height="350"></iframe>`,
      ),
  },
  {
    who: "a stranger's page around the named app's",
    body: (src: string) =>
      pageAt(
        stranger,
        `<iframe src="${escapeHtml(pageAt(app, framed(src)))}" width="700"></iframe>`,
      ),
  },
]) {
  test(`no parcel for ${who}`, async ({ page, request, baseURL }) => {
    const { id, marker } = await publish(request);
    const grant = await (await request.get(`/api/v1/parcels/${id}/view`)).json();
    for (const src of [`${baseURL}/embed/p/${id}`, grant.content_url as string]) {
      const answered = page.waitForResponse((r) => r.url() === src);
      await page.goto(body(src));
      await answered;
      // Long enough for a page that were let in to run: the one below is.
      await page.waitForTimeout(1_000);
      expect(await showing(page, marker)).toEqual([]);
      expect(ran).not.toContain(marker);
    }
    // The same parcel, by the same two ways, in the named app's own page. Its
    // report is waited for each time, before the page is left.
    for (const [i, src] of [`${baseURL}/embed/p/${id}`, grant.content_url as string].entries()) {
      await page.goto(pageAt(app, framed(src)));
      await expect.poll(() => showing(page, marker)).toHaveLength(1);
      await expect.poll(() => runs(marker)).toBe(i + 1);
    }
  });
}
