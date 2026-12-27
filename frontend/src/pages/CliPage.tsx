import { Bot, KeyRound, LogIn, Package, Upload } from 'lucide-react';
import type { ReactNode } from 'react';
import { CodeBlock } from '@/components/common/CodeBlock';
import { AppShell, PageHeader } from '@/components/layout/AppShell';
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs';
import { useDocumentTitle } from '@/hooks/useDocumentTitle';

const APT_INSTALL = `sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://apt.stridelabs.ai/pubkey.gpg | \\
  sudo tee /etc/apt/keyrings/apt-charliek.gpg > /dev/null
echo 'deb [signed-by=/etc/apt/keyrings/apt-charliek.gpg] https://apt.stridelabs.ai noble main' | \\
  sudo tee /etc/apt/sources.list.d/apt-charliek.list
sudo apt update
sudo apt install parcel`;

function Step({
  icon: Icon,
  title,
  children,
}: {
  icon: typeof Package;
  title: string;
  children: ReactNode;
}) {
  return (
    <section className="relative flex gap-4">
      <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg bg-primary/10 text-primary">
        <Icon className="h-4 w-4" aria-hidden="true" />
      </div>
      <div className="min-w-0 flex-1 space-y-3 pb-2">
        <h2 className="pt-1 text-base font-medium">{title}</h2>
        {children}
      </div>
    </section>
  );
}

function Prose({ children }: { children: ReactNode }) {
  return <p className="text-sm leading-relaxed text-muted-foreground">{children}</p>;
}

function Code({ children }: { children: ReactNode }) {
  return <code className="rounded bg-muted px-1 py-0.5 font-mono text-[12px]">{children}</code>;
}

/** `/cli`: install the CLI, sign in, publish, and install the agent skill. */
export function CliPage() {
  useDocumentTitle('CLI setup');
  const origin = window.location.origin;

  return (
    <AppShell>
      <PageHeader
        title="CLI setup"
        description="Publish from your terminal, from scripts, and from AI coding agents."
      />
      <div className="space-y-10">
        <Step icon={Package} title="1. Install the CLI">
          <Tabs defaultValue="brew">
            <TabsList>
              <TabsTrigger value="brew">Homebrew</TabsTrigger>
              <TabsTrigger value="apt">apt</TabsTrigger>
              <TabsTrigger value="source">From source</TabsTrigger>
            </TabsList>
            <TabsContent value="brew" className="space-y-2">
              <Prose>macOS and Linux.</Prose>
              <CodeBlock code="brew install charliek/tap/parcel" label="Homebrew install" />
            </TabsContent>
            <TabsContent value="apt" className="space-y-2">
              <Prose>Ubuntu 24.04+ and Debian-based distributions (amd64, arm64).</Prose>
              <CodeBlock code={APT_INSTALL} label="apt install" />
            </TabsContent>
            <TabsContent value="source" className="space-y-2">
              <Prose>
                From a checkout of the Parcel repository, with a Rust toolchain installed.
              </Prose>
              <CodeBlock code="cargo install --path crates/parcel-cli" label="cargo install" />
            </TabsContent>
          </Tabs>
        </Step>

        <Step icon={LogIn} title="2. Sign in">
          <CodeBlock code={`parcel login --server ${origin}`} label="login command" />
          <Prose>
            Your browser opens so you can sign in. The CLI then shows which account that was and
            asks before using it. Do this once on each machine: the login renews itself as you use
            it, and <Code>parcel logout</Code> ends it. Versions before 0.3 open a page here
            instead, where you approve a short code.
          </Prose>
          <Prose>
            On a machine without a browser, over SSH for example, run the same command in a terminal
            there. It shows an address to open on any other device, and then either a short code to
            type or a prompt to paste back the address your browser ended on.
          </Prose>
        </Step>

        <Step icon={Upload} title="3. Publish">
          <CodeBlock code="parcel publish index.html" label="publish command" />
          <Prose>
            You get back a private link. Publishing to an existing parcel adds a new version and
            keeps the link. Run <Code>parcel --help</Code> for every command, including{' '}
            <Code>list</Code>, <Code>open</Code>, <Code>pull</Code>, <Code>versions</Code> and{' '}
            <Code>delete</Code>.
          </Prose>
        </Step>

        <Step icon={Bot} title="4. Teach your agent">
          <CodeBlock code="parcel skill install" label="skill install command" />
          <Prose>
            Installs the skill in <Code>~/.agents/skills/parcel/</Code> and links it into Claude
            Code. Use <Code>--no-claude</Code> to skip the link or <Code>--project</Code> to install
            only in the current project. Rerun the same command after upgrading the CLI.
          </Prose>
        </Step>

        <Step icon={KeyRound} title="Scripts and CI">
          <Prose>
            A script or an agent on a machine where you have run <Code>parcel login</Code> uses your
            login, so there is nothing more to set up. An agent can't sign in for you: it should ask
            you to run <Code>parcel login</Code>.
          </Prose>
          <Prose>
            A login is for people and their machines: there is none to give a CI job yet.{' '}
            <Code>PARCEL_TOKEN</Code>, when set, is sent as it is in place of the login, and is
            never renewed.
          </Prose>
        </Step>
      </div>
    </AppShell>
  );
}
