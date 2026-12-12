import { ChevronDown, History } from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { formatDateTime, formatRelativeTime } from '@/lib/format';
import type { VersionSummary } from '@/lib/types';

/** Version selector, newest first. */
export function VersionMenu({
  versions,
  viewing,
  current,
  hrefFor,
  onOpen,
}: {
  /** The in-app path of a version (the bare address for the current one). */
  hrefFor: (version: number) => string;
  /** Go to a version's path (the viewer may ask about an unsent comment first). */
  onOpen: (href: string) => void;
  /** Newest first. */
  versions: VersionSummary[];
  viewing: number;
  current: number;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant="ghost"
          size="sm"
          className="h-7 shrink-0 gap-1 px-2 font-mono text-xs"
          aria-label={`Version ${viewing}, choose another version`}
        >
          <History className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />v{viewing}
          <ChevronDown className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" className="max-h-[min(24rem,70dvh)] w-72 overflow-y-auto">
        <DropdownMenuLabel>Versions</DropdownMenuLabel>
        <DropdownMenuRadioGroup
          value={String(viewing)}
          onValueChange={(value) => onOpen(hrefFor(Number(value)))}
        >
          {versions.map((v) => (
            <DropdownMenuRadioItem
              key={v.version}
              value={String(v.version)}
              className="items-start"
            >
              <span className="flex min-w-0 flex-1 flex-col">
                <span className="flex items-center gap-2">
                  <span className="font-mono text-xs font-medium">v{v.version}</span>
                  {v.version === current && (
                    <span className="rounded bg-primary/12 px-1.5 text-[10px] tracking-wide text-primary uppercase">
                      Current
                    </span>
                  )}
                  <span
                    className="ml-auto text-xs text-muted-foreground"
                    title={formatDateTime(v.created_at)}
                  >
                    {formatRelativeTime(v.created_at)}
                  </span>
                </span>
                {v.label && (
                  <span className="truncate text-xs text-muted-foreground">{v.label}</span>
                )}
              </span>
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
