import { type APIRequestContext, expect, type Page, test } from '@playwright/test';
import { type Elsewhere, framed, pageAt, startElsewhere } from './elsewhere';
import {
  createParcelViaApi,
  deleteParcelViaApi,
  parcelFrame,
  publishViaApi,
  uniq,
} from './helpers';

/**
 * Who has hold of a window with Parcel in it (`Cross-Origin-Opener-Policy`,
 * PLAN.md, "Content isolation"). A page that opened the viewer could post
 * messages to the parcel in its frame; a page the parcel opens still can.
 *
 * It needs the real server with the web app built in, at
 * `http://localhost:<port>`, where browsers honour the header: Vite doesn't
 * send it.
 */

// Of the first failure, not only of a retry: when this was tried by hand, a
// parcel's link to another once showed no parcel in Chromium, and the cause isn't
// known. The trace has the frames, the console and the requests.
test.use({ trace: 'retain-on-failure' });

let app = '';
let stranger = '';
let elsewhere: Elsewhere | undefined;
const ids: string[] = [];

test.beforeAll(async ({ baseURL, request }) => {
  elsewhere = await startElsewhere('opener.spec.ts', baseURL);
  ({ app, stranger } = elsewhere);
  if ((await (await request.get('/')).text()).includes('/@vite/client')) {
    throw new Error(
      "opener.spec.ts is about a header of parcel-server's, which Vite doesn't send: " +
        'start `scripts/e2e-stack.sh` and set PARCEL_E2E_BASE_URL=http://localhost:18110',
    );
  }
});

test.afterAll(() => elsewhere?.close());

test.afterEach(async ({ request }) => {
  for (const id of ids.splice(0)) await deleteParcelViaApi(request, id);
});

interface Published {
  id: string;
  marker: string;
}

/**
 * A careless parcel: it takes a message from anybody, and shows what it was
 * told. `data-listens` is there once it has heard a message of its own. `#hold`
 * opens a page of the stranger's that posts to its opener, and `links` are plain
 * links to other tabs, by id.
 */
async function publish(
  request: APIRequestContext,
  links: Record<string, string> = {},
): Promise<Published> {
  const marker = uniq('careless');
  const speaks = pageAt(stranger, `<script>opener.postMessage('you opened me', '*')</script>`);
  const anchors = Object.entries(links).map(
    ([name, to]) => `<p><a id="${name}" href="${to}" target="_blank">${name}</a></p>`,
  );
  const html =
    Buffer.from(`<!doctype html><html><head><meta charset="utf-8"><title>${marker}</title></head>
<body><h1>${marker}</h1><p id="told"></p>
<a id="hold" href="${speaks}" target="_blank" rel="opener">a window of my own</a>${anchors.join('')}
<script>
  const told = document.getElementById('told');
  addEventListener('message', (e) => {
    if (e.source === parent) return; // the viewer, or the app around it
    if (e.source === window) told.dataset.listens = 'yes';
    else told.textContent += '[' + e.data + ']';
  });
  postMessage('do I hear this?', '*');
</script></body></html>`);
  const id = await createParcelViaApi(request, { title: marker, marker, html });
  ids.push(id);
  return { id, marker };
}

/** The viewer in this tab shows the parcel. */
async function shows(tab: Page, { marker }: Published): Promise<void> {
  await expect(parcelFrame(tab).getByRole('heading', { name: marker })).toBeVisible();
}

/**
 * Posts to the frames of a window for as long as its page lives, and counts in
 * `tries` how often it tried. One that couldn't, for having no hold of the
 * window, counts too: that is what these tests are to find.
 */
const POST = `
  var tries = 0;
  const post = (at) => setInterval(() => {
    try { at().frames[0].postMessage('do it', '*'); } catch {}
    tries += 1;
  }, 50);`;

/** `tries`, evaluated where `POST` runs. */
const TRIES = () => (window as unknown as { tries: number }).tries;

/**
 * Nobody told the parcel in this tab anything, though it listens and somebody
 * tried: `tries` reads the sender's count. Call it when the parcel shows.
 */
async function wasToldNothing(tab: Page, tries: () => Promise<number>): Promise<void> {
  // Its heading shows before its listener is there, and what comes in between is
  // lost. The listener itself says that it is there, so nothing else can.
  await expect(parcelFrame(tab).locator('#told')).toHaveAttribute('data-listens', 'yes');
  // Counted, not timed: a browser may keep a page's timers waiting for longer than
  // any pause here. Several, so that the first has had the time to arrive.
  const before = await tries();
  await expect
    .poll(tries, { message: 'the sender goes on trying', timeout: 15_000 })
    .toBeGreaterThanOrEqual(before + 5);
  await expect(parcelFrame(tab).locator('#told')).toHaveText('');
  const popup = tab.waitForEvent('popup');
  await parcelFrame(tab).locator('#hold').click();
  await expect(parcelFrame(tab).locator('#told')).toHaveText('[you opened me]');
  await (await popup).close();
}

test("a page elsewhere that opens the viewer can't talk to the parcel in it", async ({
  page,
  request,
  baseURL,
}) => {
  const parcel = await publish(request);
  await page.goto(pageAt(stranger, `<script>let w; ${POST} post(() => w)</script>`));
  const popup = page.context().waitForEvent('page');
  await page.evaluate(`w = window.open('${baseURL}/p/${parcel.id}'); undefined`);
  const viewer = await popup;
  await shows(viewer, parcel);
  await wasToldNothing(viewer, () => page.evaluate(TRIES));
  expect(await page.evaluate('w.closed')).toBe(true);
  expect(await viewer.evaluate(() => window.opener)).toBeNull();
});

test('nor can a window it opened, after going to the viewer itself', async ({
  page,
  request,
  baseURL,
}) => {
  const parcel = await publish(request);
  await page.goto(pageAt(stranger, ''));
  const popup = page.waitForEvent('popup');
  const posts = pageAt(stranger, `<script>${POST} post(() => opener)</script>`);
  await page.evaluate((to) => void window.open(to), posts);
  const sender = await popup;
  await sender.waitForLoadState();
  // From the page itself: a navigation from outside is a fresh start anyway.
  await page.evaluate((to) => {
    setTimeout(() => location.assign(to), 0);
  }, `${baseURL}/p/${parcel.id}`);
  await shows(page, parcel);
  await wasToldNothing(page, () => sender.evaluate(TRIES));
});

test('nor can a parcel that opens the viewer on another parcel', async ({
  page,
  request,
  baseURL,
}) => {
  const [mine, yours] = [await publish(request), await publish(request)];
  await page.goto(`/p/${mine.id}`);
  await shows(page, mine);
  const popup = page.waitForEvent('popup');
  const inMine = parcelFrame(page).locator('h1');
  await inMine.evaluate(
    (_, [post, to]) => {
      const script = document.createElement('script');
      script.textContent = `{ const w = window.open('${to}'); ${post} post(() => w); }`;
      document.body.append(script);
    },
    [POST, `${baseURL}/p/${yours.id}`],
  );
  const viewer = await popup;
  await shows(viewer, yours);
  await wasToldNothing(viewer, () => inMine.evaluate(TRIES));
});

test('a parcel and a page it opens talk both ways', async ({ page, request }) => {
  const parcel = await publish(request);
  await page.goto(`/p/${parcel.id}`);
  await shows(page, parcel);
  const answers = pageAt(
    stranger,
    `<script>
      onmessage = (e) => opener.postMessage('heard ' + e.data, '*');
      opener.postMessage('ready', '*');
    </script>`,
  );
  const popup = page.waitForEvent('popup');
  await parcelFrame(page)
    .locator('h1')
    .evaluate((_, to) => {
      const opened = window.open(to);
      addEventListener('message', (e) => {
        if (e.source === opened && e.data === 'ready') opened?.postMessage('hello', '*');
      });
    }, answers);
  await expect(parcelFrame(page).locator('#told')).toHaveText('[ready][heard hello]');
  await (await popup).close();
});

// The frame's sandbox goes with the new window unless it says otherwise, and a
// page with this header doesn't load in a sandboxed window at all.
for (const { where, address, frame } of [
  {
    where: "Parcel's own viewer",
    address: (id: string) => `/p/${id}`,
    frame: parcelFrame,
  },
  {
    where: "a named app's frame",
    address: (id: string, parcel?: string) => pageAt(app, framed(`${parcel}/embed/p/${id}`)),
    frame: (page: Page) => page.frameLocator('#parcel'),
  },
]) {
  test(`a parcel's link to another parcel opens a working viewer from ${where}`, async ({
    page,
    request,
    baseURL,
  }) => {
    const other = await publish(request);
    const parcel = await publish(request, { viewer: `${baseURL}/p/${other.id}` });
    await page.goto(address(parcel.id, baseURL));
    await expect(frame(page).getByRole('heading', { name: parcel.marker })).toBeVisible();
    const popup = page.context().waitForEvent('page');
    await frame(page).locator('#viewer').click();
    await shows(await popup, other);
  });
}

test('"Open in new tab" shows the page that was followed to', async ({ page, request }) => {
  const marker = uniq('followed');
  const result = await publishViaApi(request, {
    metadata: { title: marker },
    files: [
      { path: 'index.html', body: `<!doctype html><h1>${marker}</h1><a href="two.html">Two</a>` },
      { path: 'two.html', body: `<!doctype html><h1>${marker} two</h1>` },
    ],
  });
  ids.push(result.parcel.id);
  await page.goto(`/p/${result.parcel.id}`);
  await parcelFrame(page).getByRole('link', { name: 'Two' }).click();
  await expect(page).toHaveURL(/page=two\.html$/);
  // The viewer opens a blank tab of its own, and sends it on.
  const popup = page.context().waitForEvent('page');
  await page.getByRole('link', { name: 'Open in new tab' }).click();
  const tab = await popup;
  await expect(tab.getByRole('heading', { name: `${marker} two` })).toBeVisible();
});
