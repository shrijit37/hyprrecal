export const pageGutterClassName =
  'px-(--page-gutter,var(--surface-padding-lg)) @3xl:px-(--page-gutter,calc(var(--surface-padding-lg)*2))'

/**
 * Columns side by side take the gutter on their outer sides only, and keep
 * the gutter's own steps where they meet, the seam, which a buyer's value
 * doesn't reach: their `0` would leave the columns touching.
 */
export const pageGutterEndClassName =
  'pe-(--page-gutter,var(--surface-padding-lg)) @3xl:pe-(--page-gutter,calc(var(--surface-padding-lg)*2))'

/** The seam on the start side, for a column whose start meets the column before it. */
export const pageSeamStartClassName =
  'ps-(--surface-padding-lg) @3xl:ps-[calc(var(--surface-padding-lg)*2)]'

/**
 * The first of two columns that sit side by side once the block passes the
 * gutter's step, and stand alone below it: the gutter on both sides, and the
 * seam on its end side once the second column sits beside it.
 */
export const pageGutterSplitClassName =
  'ps-(--page-gutter,var(--surface-padding-lg)) pe-(--page-gutter,var(--surface-padding-lg)) @3xl:ps-(--page-gutter,calc(var(--surface-padding-lg)*2)) @3xl:pe-[calc(var(--surface-padding-lg)*2)]'

/** For a surface inside a block that isn't the page, such as a drawer: the gutter's own steps, whatever the buyer set. */
export const pageGutterResetClassName = '[--page-gutter:initial]'

/** The gutter as scroll padding, so a scroller that sits on the gutter snaps and scrolls to it. */
export const pageGutterScrollClassName =
  'scroll-px-(--page-gutter,var(--surface-padding-lg)) @3xl:scroll-px-(--page-gutter,calc(var(--surface-padding-lg)*2))'

/**
 * The top and bottom padding of an app page, such as a settings screen or a
 * dashboard: the gutter's own steps, so its content sits as far from its top
 * and bottom as from its sides. A buyer sets it with `--page-padding`, read as
 * a fallback as `--page-gutter` is: `0` when their own layout pads the page.
 * It goes inside the block's `@container` root, as the gutter does.
 */
export const pagePaddingClassName =
  'py-(--page-padding,var(--surface-padding-lg)) @3xl:py-(--page-padding,calc(var(--surface-padding-lg)*2))'

/** The page padding's top alone, for a page whose top and bottom sit on different elements. */
export const pagePaddingTopClassName =
  'pt-(--page-padding,var(--surface-padding-lg)) @3xl:pt-(--page-padding,calc(var(--surface-padding-lg)*2))'

/** The page padding's bottom alone. */
export const pagePaddingBottomClassName =
  'pb-(--page-padding,var(--surface-padding-lg)) @3xl:pb-(--page-padding,calc(var(--surface-padding-lg)*2))'

/**
 * The top and bottom padding of a marketing section, such as a hero or a
 * pricing table, roomier than an app page's so sections stacked on a page
 * breathe. A buyer sets it with `--section-padding`.
 */
export const sectionPaddingClassName =
  'py-(--section-padding,calc(var(--surface-padding-lg)*3)) @3xl:py-(--section-padding,calc(var(--surface-padding-lg)*5))'

/** The section padding's top alone, for a section whose top and bottom sit on different elements. */
export const sectionPaddingTopClassName =
  'pt-(--section-padding,calc(var(--surface-padding-lg)*3)) @3xl:pt-(--section-padding,calc(var(--surface-padding-lg)*5))'

/** The section padding's bottom alone. */
export const sectionPaddingBottomClassName =
  'pb-(--section-padding,calc(var(--surface-padding-lg)*3)) @3xl:pb-(--section-padding,calc(var(--surface-padding-lg)*5))'
