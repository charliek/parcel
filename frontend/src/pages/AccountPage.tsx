import { LogOut } from 'lucide-react';
import { type ReactNode, useState } from 'react';
import { Link } from 'react-router-dom';
import { SignOutEverywhereDialog } from '@/components/auth/SignOutEverywhereDialog';
import { AppShell, PageHeader } from '@/components/layout/AppShell';
import { Button } from '@/components/ui/button';
import { useDocumentTitle } from '@/hooks/useDocumentTitle';
import { useMe } from '@/hooks/useSession';
import { useIsDevAuth } from '@/stores/server-info.store';

function Panel({
  id,
  title,
  action,
  children,
}: {
  id: string;
  title: string;
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section
      className="flex flex-col gap-4 rounded-xl border bg-card p-5 sm:flex-row sm:items-center"
      aria-labelledby={id}
    >
      <div className="min-w-0 flex-1 space-y-1">
        <h2 id={id} className="text-base font-medium">
          {title}
        </h2>
        <div className="space-y-2 text-sm break-words text-muted-foreground">{children}</div>
      </div>
      {action}
    </section>
  );
}

/** `/account`: who this browser is signed in as, and a way to end every web session. */
export function AccountPage() {
  useDocumentTitle('Account');
  const me = useMe();
  // Dev mode has no sessions to end, and no provider to send anyone to.
  const devAuth = useIsDevAuth();
  const [confirm, setConfirm] = useState(false);
  if (!me) return null;

  return (
    <AppShell>
      <PageHeader title="Account" description="Your sign-in to Parcel." />
      <div className="space-y-4">
        <Panel
          id="web-sign-in"
          title="Web sign-in"
          action={
            !devAuth && (
              <Button variant="outline" className="shrink-0" onClick={() => setConfirm(true)}>
                <LogOut />
                Sign out everywhere
              </Button>
            )
          }
        >
          <p>
            Signed in as <span className="font-medium text-foreground">{me.email}</span>
            {me.signed_in_with && (
              <>
                {' '}
                with <span className="font-medium text-foreground">{me.signed_in_with}</span>
              </>
            )}
            .
          </p>
          <p>
            {devAuth
              ? 'This server runs in dev auth mode: every request is this user, so there is nothing to sign out of.'
              : 'Lost a laptop, or signed in on a shared computer? Sign out everywhere ends web sessions only: every browser, this one included.'}
          </p>
        </Panel>

        {!devAuth && (
          <Panel id="command-line" title="Command line">
            <p>
              <code className="font-mono text-[0.9em]">parcel logout</code> ends the sign-in of the
              machine it runs on. To see the others, or to end one on a machine you no longer have,
              go to your sign-in provider.{' '}
              <Link className="text-primary hover:underline" to="/cli">
                CLI setup
              </Link>
            </p>
          </Panel>
        )}
      </div>
      {!devAuth && <SignOutEverywhereDialog open={confirm} onOpenChange={setConfirm} />}
    </AppShell>
  );
}
