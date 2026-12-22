export const targets = {
  x86_64: {
    floor: "12.0", sdk: "12.0", file: `${import.meta.dir}/x86_64.json.gz`,
    sha256: "ac07f28c09e6a3b09a1c01f1535ee71abe8017beaedd09181c8f08936a510ffd",
  },
  arm64: {
    floor: "12.0", sdk: "12.0", file: `${import.meta.dir}/arm64.json.gz`,
    sha256: "ac07f28c09e6a3b09a1c01f1535ee71abe8017beaedd09181c8f08936a510ffd",
  },
} as const;
export type Arch = keyof typeof targets;
export type Index = { arch: Arch; hash: string; libraries: Record<string, [links: string[], exports: string[]]> };

export function architecture(name: string): Arch {
  if (name !== "arm64" && name !== "x86_64") throw Error(`Unknown architecture: ${name}`);
  return name;
}

if (import.meta.main) console.log(targets[architecture(process.argv[2])].floor);
