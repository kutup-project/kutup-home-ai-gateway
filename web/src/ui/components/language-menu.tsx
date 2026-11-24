import { Check } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { LANGUAGES, languageOf } from '../../languages'
import { Button } from './button'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from './dropdown-menu'

/**
 * The interface languages (`src/languages.ts`), each named in itself. The same file in every
 * Kutup Home app; it lists whatever the registry holds, so a new language needs no change here.
 *
 * `onChrome` says which surface it is standing on: the rail (chrome tokens) or the auth
 * screens, which have no rail and sit on `bg-muted`, where the content tokens fit.
 */
export function LanguageMenu({ onChrome = true }: { onChrome?: boolean } = {}) {
  const { t, i18n } = useTranslation()
  const current = languageOf(i18n.resolvedLanguage)

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button
          variant={onChrome ? 'chrome' : 'outline'}
          size="sm"
          className={onChrome ? 'border border-chrome-border' : undefined}
          aria-label={t('common.switchLanguage')}
          title={current.name}
        >
          {current.code.toUpperCase()}
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {LANGUAGES.map((l) => (
          <DropdownMenuItem key={l.code} lang={l.code} onSelect={() => void i18n.changeLanguage(l.code)}>
            {l.name}
            {l.code === current.code && <Check className="ml-auto" aria-hidden />}
          </DropdownMenuItem>
        ))}
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/** The same choice inside another menu (the user menu), as a submenu. */
export function LanguageSubmenu() {
  const { t, i18n } = useTranslation()
  const current = languageOf(i18n.resolvedLanguage)

  return (
    <DropdownMenuSub>
      <DropdownMenuSubTrigger>
        <span className="text-muted-foreground">{t('shell.language')}</span>
        <span className="ml-auto">{current.name}</span>
      </DropdownMenuSubTrigger>
      <DropdownMenuSubContent>
        <DropdownMenuRadioGroup value={current.code} onValueChange={(code) => void i18n.changeLanguage(code)}>
          {LANGUAGES.map((l) => (
            <DropdownMenuRadioItem key={l.code} value={l.code} lang={l.code}>
              {l.name}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuSubContent>
    </DropdownMenuSub>
  )
}
