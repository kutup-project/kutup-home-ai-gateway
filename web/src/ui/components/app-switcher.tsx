import * as DropdownMenuPrimitive from '@radix-ui/react-dropdown-menu'
import {
  BookOpen,
  Captions,
  CodeXml,
  Cpu,
  Download,
  Film,
  Folder,
  Globe,
  Grip,
  House,
  Images,
  MessagesSquare,
  Music,
  Search,
  Server,
  Tv,
  UserRound,
  type LucideIcon,
} from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { cn } from '../lib/cn'
import { Button } from './button'
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from './dropdown-menu'

/*
 * Kutup's app switcher (packages/ui app-switcher), for Kutup Home, where the list comes from
 * kutup-home-accounts and not from the build. The same file in every Kutup Home app.
 */

/** One entry, as kutup-home-accounts gives it. */
export interface SwitcherApp {
  id: string
  name: string
  /** Absolute URL on the app's own origin. */
  url: string
  kind: string
  /** A glyph's name. */
  icon: string | null
}

/** `GET /api/apps`. */
export interface AppList {
  /** Id of the app that is showing the menu. */
  current: string
  apps: SwitcherApp[]
}

/** The names kutup-home-accounts accepts as `icon` (its src/apps.rs). */
const GLYPHS: Record<string, LucideIcon> = {
  account: UserRound,
  book: BookOpen,
  chat: MessagesSquare,
  code: CodeXml,
  cpu: Cpu,
  download: Download,
  film: Film,
  files: Folder,
  globe: Globe,
  home: House,
  music: Music,
  photos: Images,
  search: Search,
  server: Server,
  subtitles: Captions,
  tv: Tv,
}

const TILE = 'flex min-w-0 flex-col items-center gap-2 rounded-lg px-2 pb-2.5 pt-3 text-sm outline-none transition-colors'

function Tile({ app, name, current }: { app: SwitcherApp; name: string; current: boolean }) {
  const Glyph = app.icon && Object.hasOwn(GLYPHS, app.icon) ? GLYPHS[app.icon] : undefined
  return (
    <>
      <span
        aria-hidden
        className={cn(
          'flex size-12 shrink-0 items-center justify-center rounded-xl font-display text-lg font-semibold [&_svg]:size-6',
          current ? 'bg-primary text-primary-foreground' : 'bg-muted text-primary',
        )}
      >
        {Glyph ? <Glyph /> : Array.from(name)[0]?.toLocaleUpperCase()}
      </span>
      {/* always two lines high, so the tiles of a row stay aligned */}
      <span className="line-clamp-2 h-10 w-full break-words text-center leading-5" title={name}>
        {name}
      </span>
    </>
  )
}

/**
 * The apps menu, top right beside the account menu. The current app is marked and is no link;
 * the others open in a new tab, so the work in this one is not lost.
 *
 * The button's box is always there, empty until there is another app to go to: nothing in the
 * header moves when the list arrives.
 */
export function AppSwitcher({ list }: { list: AppList | null }) {
  const { t } = useTranslation()
  const others = list?.apps.some((app) => app.id !== list.current) ?? false

  return (
    <div className="size-9 shrink-0">
      {list && others ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button variant="ghost" size="icon" aria-label={t('shell.switchApp')} title={t('shell.apps')}>
              <Grip />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent
            align="end"
            sideOffset={8}
            collisionPadding={8}
            className="max-h-[var(--radix-dropdown-menu-content-available-height)] w-80 max-w-[calc(100vw-1rem)] overflow-y-auto rounded-xl p-3"
          >
            <DropdownMenuPrimitive.Label className="px-1 pb-2 text-xs font-medium uppercase tracking-wide text-muted-foreground">
              {t('shell.apps')}
            </DropdownMenuPrimitive.Label>
            <div className="grid grid-cols-3 gap-2">
              {list.apps.map((app) => {
                const current = app.id === list.current
                const name = app.kind === 'account' ? t('shell.accountApp') : app.name
                return (
                  <DropdownMenuPrimitive.Item key={app.id} asChild disabled={current} textValue={name}>
                    {current ? (
                      <span aria-current="page" className={cn(TILE, 'cursor-default bg-accent font-medium')}>
                        <Tile app={app} name={name} current />
                      </span>
                    ) : (
                      <a
                        href={app.url}
                        target="_blank"
                        rel="noopener noreferrer"
                        className={cn(TILE, 'hover:bg-accent focus:bg-accent focus-visible:ring-2 focus-visible:ring-ring')}
                      >
                        <Tile app={app} name={name} current={false} />
                      </a>
                    )}
                  </DropdownMenuPrimitive.Item>
                )
              })}
            </div>
          </DropdownMenuContent>
        </DropdownMenu>
      ) : null}
    </div>
  )
}
