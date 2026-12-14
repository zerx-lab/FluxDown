/**
 * Packed unsigned 32-bit Mach-O versions compare exactly as JS numbers.
 * The caller validates versions and supplies all normalized import requirements.
 */
export function accepts(
  minOS: number,
  floor: number,
  needs: readonly { weak: boolean; available: boolean }[],
): boolean {
  return minOS <= floor && needs.every(need => need.weak || need.available);
}
