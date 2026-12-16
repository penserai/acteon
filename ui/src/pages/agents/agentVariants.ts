export function adminVariant(s: string | undefined): 'success' | 'warning' | 'error' {
  switch (s) {
    case 'suspended':
      return 'warning'
    case 'banned':
      return 'error'
    default:
      return 'success'
  }
}

export function statusVariant(s: string): 'success' | 'warning' | 'error' | 'neutral' {
  switch (s) {
    case 'online':
      return 'success'
    case 'idle':
      return 'warning'
    case 'dead':
      return 'error'
    default:
      return 'neutral'
  }
}
