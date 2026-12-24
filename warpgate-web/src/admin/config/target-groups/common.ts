import type { BootstrapThemeColor } from 'gateway/lib/api'

export const VALID_COLORS: BootstrapThemeColor[] = [
    'Primary',
    'Secondary',
    'Success',
    'Danger',
    'Warning',
    'Info',
    'Light',
    'Dark',
]
export const VALID_CHOICES = ['' as BootstrapThemeColor | '', ...VALID_COLORS]

// The stored values are Bootstrap's names; these say what the theme draws.
export const COLOR_LABELS: Record<BootstrapThemeColor | '', string> = {
    '': 'None',
    Primary: 'Blue',
    Secondary: 'Grey',
    Success: 'Green',
    Danger: 'Red',
    Warning: 'Amber',
    Info: 'Teal',
    Light: 'Faint',
    Dark: 'Contrast',
}
