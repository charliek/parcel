import { createServer, type IncomingMessage, type Server } from 'node:http';

/**
 * Pages that aren't Parcel's, for the specs about frames and windows across
 * origins: those of the one app the stack names (`PARCEL_EMBED_ORIGINS`), at the
 * port after its own (`scripts/e2e-stack.sh`), and at the next port those of a
 * stranger. All are ports of one site, `localhost`.
 */

/** The sandbox a named app gives its frame (deploy/README.md, "Parcels in another app"). */
export const SANDBOX =
  'allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads';

export const escapeHtml = (html: string) =>
  html.replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;');

/** A frame as a named app writes it. */
export function framed(
  src: string,
  attributes = `sandbox="${SANDBOX}" referrerpolicy="origin"`,
): string {
  return `<iframe id="parcel" src="${escapeHtml(src)}" ${attributes} width="600" height="300"></iframe>`;
}

/** The address of a page with this body, at one of the two origins. */
export function pageAt(origin: string, body: string): string {
  return `${origin}/page?body=${encodeURIComponent(body)}`;
}

export interface Elsewhere {
  /** The origin of the app the stack names. */
  app: string;
  /** The origin of the stranger. */
  stranger: string;
  close: () => Promise<void>;
}

function serve(port: number, onRequest?: (url: URL) => void): Promise<Server> {
  const server = createServer((req: IncomingMessage, res) => {
    const url = new URL(req.url ?? '/', 'http://localhost');
    onRequest?.(url);
    res.setHeader('access-control-allow-origin', '*');
    res.setHeader('content-type', 'text/html; charset=utf-8');
    res.end(`<!doctype html><title>page</title>${url.searchParams.get('body') ?? '<p>elsewhere'}`);
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(port, () => resolve(server));
  });
}

/**
 * Start both, at the two ports after `baseURL`'s. `spec` is the file that asks,
 * for what it says where that can't be.
 */
export async function startElsewhere(
  spec: string,
  baseURL: string | undefined,
  onRequest?: (url: URL) => void,
): Promise<Elsewhere> {
  const base = new URL(baseURL ?? '');
  const port = Number(base.port);
  if (base.protocol !== 'http:' || base.hostname !== 'localhost' || !port) {
    throw new Error(
      `${spec} runs at http://localhost:<port> only, not at ${base.origin}: ` +
        'start `scripts/e2e-stack.sh` and set PARCEL_E2E_BASE_URL=http://localhost:18110',
    );
  }
  const servers = [await serve(port + 1, onRequest), await serve(port + 2, onRequest)];
  return {
    app: `http://localhost:${port + 1}`,
    stranger: `http://localhost:${port + 2}`,
    close: async () => {
      for (const server of servers.splice(0)) {
        server.closeAllConnections();
        await new Promise((resolve) => server.close(resolve));
      }
    },
  };
}
