import { expect, type Page, test } from '@playwright/test';
import {
  createParcelViaApi,
  deleteParcelViaApi,
  parcelFrame,
  publishViaApi,
  uniq,
} from './helpers';

const ids: string[] = [];

test.afterEach(async ({ request }) => {
  for (const id of ids.splice(0)) await deleteParcelViaApi(request, id);
});

/** Shows, in `#got`, the type of every message the viewer posts to this document. */
const RECORDER = `<p id="got"></p><script>
  const got = [];
  addEventListener('message', (e) => {
    if (e.data && e.data.source === 'parcel-viewer') {
      got.push(e.data.type);
      document.getElementById('got').textContent = got.join(',');
    }
  });
</script>`;

function page(marker: string, body: string): Buffer {
  return Buffer.from(
    `<!doctype html><html><head><meta charset="utf-8"><title>${marker}</title></head>` +
      `<body><h1 id="marker">${marker}</h1>${body}${RECORDER}</body></html>`,
  );
}

test('the viewer talks only to the parcel page it loaded', async ({
  page: viewer,
  request,
  baseURL,
}) => {
  // B stands in for any other document the frame can be navigated to: it is
  // sandboxed on the same "null" origin, but its token isn't the viewer's.
  // It also forges a `ready` of its own.
  const markerB = uniq('elsewhere');
  const idB = await createParcelViaApi(request, {
    title: uniq('e2e-bridge-b'),
    marker: markerB,
    html: page(
      markerB,
      `<script>parent.postMessage({ source: 'parcel-helper', type: 'ready', path: 'index.html',
        title: 'x', version: 1, token: 'forged' }, '*');</script>`,
    ),
  });
  ids.push(idB);
  const grantB = await (await request.get(`/api/v1/parcels/${idB}/view`)).json();

  const markerA = uniq('parcel');
  const idA = await createParcelViaApi(request, {
    title: uniq('e2e-bridge-a'),
    marker: markerA,
    html: page(
      markerA,
      `<p><a id="ext" href="${baseURL}/">Another origin</a></p>` +
        `<p><a id="to-b" href="${grantB.content_url}">Same origin, another page</a></p>`,
    ),
  });
  ids.push(idA);
  // A pin on A's index.html (which is also B's path).
  const comment = await request.post(`/api/v1/parcels/${idA}/comments`, {
    data: { body: 'pin me', anchor: { path: 'index.html', selector: 'h1#marker', text: markerA } },
  });
  expect(comment.status()).toBe(201);

  await viewer.goto(`/p/${idA}`);
  const frame = parcelFrame(viewer);
  await expect(frame.getByRole('heading', { name: markerA })).toBeVisible();

  // The real page proves itself and gets the state.
  const commentButton = viewer.getByRole('banner').getByRole('button', { name: /^Comment/ });
  await commentButton.click();
  await expect(frame.locator('#got')).toContainText('comment-mode');
  await expect(frame.locator('#got')).toContainText('pins');
  await viewer.getByRole('button', { name: 'Done' }).click();

  // A link to another origin opens a new tab; the frame stays on the parcel.
  const popup = viewer.context().waitForEvent('page');
  await frame.locator('#ext').click();
  await (await popup).close();
  await expect(frame.locator('#ext')).toHaveAttribute('target', '_blank');
  await expect(frame.locator('#ext')).toHaveAttribute('rel', 'noopener noreferrer');
  await expect(frame.getByRole('heading', { name: markerA })).toBeVisible();

  // A same-origin link navigates the frame, to a document the viewer didn't load.
  await frame.locator('#to-b').click();
  await expect(frame.getByRole('heading', { name: markerB })).toBeVisible();
  await expect(frame.locator('#got')).toHaveText(/^hello(,hello)*$/);

  // Nothing but `hello` reaches it, whatever the viewer does next; and its
  // clicks don't become comments.
  await commentButton.click();
  await commentButton.click();
  await expect(viewer.getByText('Pick a spot on the page to comment on it.')).toBeVisible();
  await frame.getByRole('heading', { name: markerB }).click();
  await viewer.waitForTimeout(1500);
  await expect(frame.locator('#got')).toHaveText(/^hello(,hello)*$/);
  const panel = viewer.getByRole('complementary', { name: 'Comments' });
  await expect(panel.getByRole('textbox', { name: 'Add a comment' })).toBeVisible();
  await expect(panel.getByRole('textbox', { name: 'Comment on this spot' })).toHaveCount(0);
});

/** The types of the messages the helper sent to this viewer, in order. */
async function recordMessages(page: Page): Promise<() => Promise<string[]>> {
  await page.addInitScript(() => {
    const seen: string[] = [];
    Object.assign(window, { seenFromHelper: seen });
    window.addEventListener('message', (e) => {
      if (e.data?.source === 'parcel-helper') seen.push(e.data.type);
    });
  });
  return () =>
    page.evaluate(() => (window as unknown as { seenFromHelper: string[] }).seenFromHelper);
}

test('the page says when it leaves, and the history brings it back', async ({ page, request }) => {
  const marker = uniq('leaving');
  const result = await publishViaApi(request, {
    metadata: { title: marker },
    files: [
      { path: 'index.html', body: `<!doctype html><h1>${marker}</h1><a href="two.html">Two</a>` },
      { path: 'two.html', body: '<!doctype html><h1>Page two</h1>' },
    ],
  });
  ids.push(result.parcel.id);
  const messages = await recordMessages(page);
  await page.goto(`/p/${result.parcel.id}`);
  const frame = parcelFrame(page);
  await expect(frame.getByRole('heading', { name: marker })).toBeVisible();
  await expect.poll(messages).toContain('ready');
  expect(await messages()).not.toContain('bye');

  await frame.getByRole('link', { name: 'Two' }).click();
  await expect(frame.getByRole('heading', { name: 'Page two' })).toBeVisible();
  await expect.poll(messages).toContain('bye');
  await expect(page).toHaveURL(/page=two\.html$/);

  await page.goBack();
  await expect(frame.getByRole('heading', { name: marker })).toBeVisible();
  // And the two talk again: a click in comment mode arrives as an anchor.
  await page
    .getByRole('banner')
    .getByRole('button', { name: /^Comment/ })
    .click();
  await expect(page.getByText('Pick a spot on the page to comment on it.')).toBeVisible();
  await frame.getByRole('heading', { name: marker }).click();
  await expect(page.getByRole('textbox', { name: 'Comment on this spot' })).toBeVisible();
});

test('the helper is quiet only when it can see that another app frames it', async ({
  page,
  request,
  baseURL,
}) => {
  const marker = uniq('ancestors');
  const id = await createParcelViaApi(request, { title: marker, marker });
  ids.push(id);
  // What browsers show the page of who frames it (PLAN.md, "Page helper"). The
  // real thing can't be replaced from outside, so the script gets it rewritten.
  let ancestors = '';
  await page.route('**/_parcel/helper.*.js', async (route) => {
    const response = await route.fetch();
    const script = await response.text();
    expect(script.split('location.ancestorOrigins')).toHaveLength(2);
    await route.fulfill({
      response,
      headers: { ...response.headers(), 'cache-control': 'no-store' },
      body: script.replace('location.ancestorOrigins', `(${ancestors})`),
    });
  });
  const messages = await recordMessages(page);
  for (const [seen, talks] of [
    [JSON.stringify([baseURL]), true],
    [JSON.stringify([baseURL, 'http://other.test']), true],
    ['["null"]', true],
    ['[]', true],
    ['undefined', true],
    ['(() => { throw new Error("no") })()', true],
    ['["http://other.test"]', false],
    [JSON.stringify(['http://other.test', baseURL]), false],
  ] as const) {
    ancestors = seen;
    await page.goto(`/p/${id}`);
    const frame = parcelFrame(page);
    await expect(frame.getByRole('heading', { name: marker })).toBeVisible();
    if (talks) {
      await expect.poll(messages, seen).toContain('ready');
    } else {
      await page.waitForTimeout(1_000);
      expect(await messages(), seen).toEqual([]);
    }
  }
});
