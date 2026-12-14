export const targets = {
  x86_64: {
    floor: "10.15.7", sdk: "10.15", file: `${import.meta.dir}/x86_64.json.gz`,
    sha256: "ac75d9e0eb619881f5aa6240689fce862dcb8e123f710032b7409ff5f4c3d18b",
  },
  arm64: {
    floor: "11.0", sdk: "11.0", file: `${import.meta.dir}/arm64.json.gz`,
    sha256: "d3feee3ef9c6016b526e1901013f264467bb927865a03422a9cb925991cc9783",
  },
} as const;
export type Arch = keyof typeof targets;
export type Index = { arch: Arch; hash: string; libraries: Record<string, [links: string[], exports: string[]]> };

export function architecture(name: string): Arch {
  if (name !== "arm64" && name !== "x86_64") throw Error(`Unknown architecture: ${name}`);
  return name;
}

if (import.meta.main) console.log(targets[architecture(process.argv[2])].floor);
