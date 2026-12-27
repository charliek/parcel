import { expect, test } from '@playwright/test';
import { catchSignIn, patchJson, stubServerInfo, stubSignedOut } from './helpers';

const slauth = { id: 'slauth', label: 'slauth' };

test('the account page says who is signed in and what signing out ends', async ({ page }) => {
  await stubServerInfo(page, { providers: [{ id: 'okta', label: 'Acme Okta' }] });
  await patchJson(page, '**/api/v1/me', (me) => ({ ...me, signed_in_with: 'Acme Okta' }));
  await page.goto('/account');
  await expect(page.getByRole('heading', { name: 'Account', level: 1 })).toBeVisible();
  const web = page.getByRole('region', { name: 'Web sign-in' });
  await expect(web).toContainText('Signed in as e2e@example.com with Acme Okta.');
  await expect(web).toContainText('Sign out everywhere ends web sessions only');
  await expect(page.getByRole('region', { name: 'Command line' })).toContainText(
    'to end one on a machine you no longer have, go to your sign-in provider',
  );
  await web.getByRole('button', { name: 'Sign out everywhere' }).click();
  await expect(page.getByRole('alertdialog', { name: 'Sign out everywhere?' })).toContainText(
    'command-line sign-ins keep working',
  );
});

test('in dev mode the account page has nothing to sign out of', async ({ page }) => {
  await page.goto('/account');
  const web = page.getByRole('region', { name: 'Web sign-in' });
  await expect(web).toContainText('Signed in as e2e@example.com.');
  await expect(web).toContainText('dev auth mode');
  await expect(page.getByRole('button', { name: 'Sign out everywhere' })).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Command line' })).toHaveCount(0);
});

test('old links go to the new pages, replacing the history entry', async ({ page }) => {
  for (const [old, now, heading] of [
    ['/tokens', '/account', 'Account'],
    ['/device?code=BCDF-GHJK', '/cli', 'CLI setup'],
  ]) {
    await page.goto('/tags');
    await page.goto(old);
    await expect(page.getByRole('heading', { name: heading, level: 1 })).toBeVisible();
    const url = new URL(page.url());
    expect(`${url.pathname}${url.search}`).toBe(now);
    // Back leaves in one step: the old address isn't left behind to bounce off.
    await page.goBack();
    await expect(page).toHaveURL(/\/tags$/);
  }
});

test('signed out, an old link signs in to the new page, without its query', async ({ page }) => {
  await stubServerInfo(page, { providers: [slauth] });
  await stubSignedOut(page);
  const seen = await catchSignIn(page);
  const signIn = page.getByRole('link', { name: 'Sign in with slauth' });

  await page.goto('/device?code=BCDF-GHJK');
  await expect(signIn).toHaveAttribute('href', '/auth/login?provider=slauth&return_to=%2Fcli');
  await expect(page).toHaveURL(/\/cli$/);
  await page.goto('/tokens');
  await expect(signIn).toHaveAttribute('href', '/auth/login?provider=slauth&return_to=%2Faccount');
  await expect(page).toHaveURL(/\/account$/);
  expect(seen).toHaveLength(0);

  // Going straight back through the provider carries the new address too.
  await page.evaluate(() => localStorage.setItem('parcel_signed_in', '1'));
  await page.goto('/device?code=BCDF-GHJK');
  await expect(page.getByRole('heading', { name: 'At the provider' })).toBeVisible();
  expect(seen.map((u) => `${u.pathname}${u.search}`)).toEqual([
    '/auth/login?provider=slauth&return_to=%2Fcli',
  ]);
});
