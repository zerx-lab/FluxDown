# ─────────────────────────────────────────────
# 部署在 x86_64 服务器，镜像由本机（Apple Silicon）跨架构构建（task -g deploy:website）。
# 边界（改本文件前读）：
#   - 只有 runtime 阶段是目标架构，且不得有 RUN：任何目标架构 RUN 都会落到 QEMU / Rosetta 模拟，
#     慢一个数量级（npm install 曾在模拟下跑 10 分钟以上未完成）。
#   - 安装与构建都在 $BUILDPLATFORM 原生执行；生产依赖用 bun --os/--cpu 按目标架构取原生预编译包，
#     并且 --ignore-scripts：新增依赖若要靠 postinstall 才能在运行期工作（node-gyp 现编等），
#     这里装不出来，须改为装目标架构预编译包或另行处理。
#   - 依赖以已提交的 bun.lock 为准（--frozen-lockfile）：改 package.json 必须同回合 bun install 更新锁文件。
#   - BUN_VERSION 与本地开发用的 bun 对齐，锁文件格式随 bun 版本演进。
# ─────────────────────────────────────────────
ARG BUN_VERSION=1.5.0

FROM --platform=$BUILDPLATFORM oven/bun:${BUN_VERSION}-alpine AS bun

# ─────────────────────────────────────────────
# Stage 1: Build（构建机原生架构）
# astro CLI 的 shebang 是 node：bun 只负责安装与跑脚本，astro check / build 仍由 node 执行，与本地一致。
# ─────────────────────────────────────────────
FROM --platform=$BUILDPLATFORM node:22-alpine AS builder

COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
WORKDIR /app

COPY package.json bun.lock ./
RUN --mount=type=cache,target=/root/.bun/install/cache \
    bun install --frozen-lockfile

COPY . .

# 构建时不需要 .env，环境变量在运行时注入
# 但 Astro 在构建时会读取 import.meta.env 中的公开变量（PUBLIC_ 前缀）
# 本项目所有 env 变量均为服务端运行时变量，构建时无需注入
# 唯一例外：站点挂载前缀（astro base）构建期固化，空串 = 根部署，/v2 = 子路径部署
ARG SITE_BASE=""
RUN SITE_BASE="${SITE_BASE}" bun run build

# ─────────────────────────────────────────────
# Stage 2: 生产依赖（构建机原生架构执行，按目标架构取原生包）
# ─────────────────────────────────────────────
FROM --platform=$BUILDPLATFORM node:22-alpine AS deps

COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
WORKDIR /app

COPY package.json bun.lock ./
ARG TARGETARCH
RUN --mount=type=cache,target=/root/.bun/install/cache \
    case "${TARGETARCH}" in \
      amd64) CPU=x64 ;; \
      arm64) CPU=arm64 ;; \
      *) echo "unsupported TARGETARCH ${TARGETARCH}" >&2; exit 1 ;; \
    esac && \
    bun install --frozen-lockfile --production --ignore-scripts --os=linux --cpu="${CPU}"

# ─────────────────────────────────────────────
# Stage 3: Production（目标架构；只允许 COPY，不得 RUN）
# ─────────────────────────────────────────────
FROM node:22-alpine AS runtime

WORKDIR /app

ENV NODE_ENV=production
ENV HOST=0.0.0.0
ENV PORT=4321

COPY --from=builder /app/dist ./dist
COPY --from=deps /app/node_modules ./node_modules

EXPOSE 4321

# @astrojs/node standalone 模式的入口
CMD ["node", "./dist/server/entry.mjs"]
