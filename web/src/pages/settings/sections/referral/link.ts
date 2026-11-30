// 推广链接：官网定价页自动带上推荐码。
export function referralLink(code: string): string {
  return `https://fluxdown.com/pricing/?ref=${encodeURIComponent(code)}`
}
