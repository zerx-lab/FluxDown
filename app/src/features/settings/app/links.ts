// 官网与仓库的地址。
const SITE = "https://fluxdown.com";
const REPOSITORY = "https://github.com/zerx-lab/FluxDown";

export const LINKS = {
  site: SITE,
  sponsor: `${SITE}/sponsor`,
  privacy: `${SITE}/privacy`,
  changelog: `${SITE}/changelog`,
  license: `${REPOSITORY}/blob/main/LICENSE`,
  dependencies: `${REPOSITORY}/blob/main/Cargo.lock`,
  releases: `${REPOSITORY}/releases`,
  issues: `${REPOSITORY}/issues`,
} as const;
