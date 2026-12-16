'use client'

import { type ReactNode, useId } from 'react'

import {
  Card,
  CardAction,
  CardDescription,
  CardFooter,
  CardHeader,
  CardSection,
  CardTitle,
} from '@/components/kino/card'
import {
  type ThemeCrossover,
  type ThemeIcon,
  ThemeSegmentedControl,
} from '@/components/kino/theme-switcher'

/** A settings card: its rows run to the edges under the header's border, with an optional footer. */
export function SettingsCard({
  title,
  description,
  action,
  titleId,
  children,
  footer,
  className,
}: {
  title: ReactNode
  description?: ReactNode
  /** At the end of the header's first row, such as a count or a button. */
  action?: ReactNode
  /** The title's id, for a part the card names. */
  titleId?: string
  children: ReactNode
  footer?: ReactNode
  className?: string
}) {
  return (
    <Card className={className}>
      <CardHeader className='border-b'>
        <CardTitle id={titleId}>{title}</CardTitle>
        {description ? <CardDescription>{description}</CardDescription> : null}
        {action ? <CardAction>{action}</CardAction> : null}
      </CardHeader>
      <CardSection>{children}</CardSection>
      {footer ? <CardFooter>{footer}</CardFooter> : null}
    </Card>
  )
}

/** How the switchers move: the toggle's icon, and the page's crossover. */
export interface ThemeDirection {
  icon: ThemeIcon
  crossover: ThemeCrossover
}

/** Settings, Appearance: the theme with its labels, as the Preferences demo shows it. */
export function AppearanceCard({ crossover }: Partial<ThemeDirection>) {
  const id = useId()
  return (
    <SettingsCard
      title='Appearance'
      description='Saved on this device, for every workspace.'
    >
      <div className='flex flex-col gap-2.5 px-(--surface-padding) py-3 @md:flex-row @md:items-center @md:gap-4'>
        <div className='flex min-w-0 flex-1 flex-col gap-0.5'>
          <span id={`${id}-label`} className='text-sm font-medium'>
            Theme
          </span>
          <span id={`${id}-description`} className='text-muted-foreground text-xs'>
            Light, dark, or the same as your device.
          </span>
        </div>
        <ThemeSegmentedControl
          crossover={crossover}
          aria-labelledby={`${id}-label`}
          aria-describedby={`${id}-description`}
          className='shrink-0'
        />
      </div>
    </SettingsCard>
  )
}

export function ThemeSwitcher4() {
  return (
    <div className='@container w-full max-w-md'>
      <AppearanceCard />
    </div>
  )
}