import { describe, expect, test } from 'bun:test'
import { AVATAR_SOURCE_MAX_BYTES } from './params'
import { METHOD } from './method'

// tsconfig 未引入 Bun 类型，仅声明测试用到的最小接口。
declare const Bun: { file(path: URL): { text(): Promise<string> } }

const rust = (relative: string) => Bun.file(new URL(`../../../../../native/protocol/src/${relative}`, import.meta.url)).text()

describe('头像协议镜像与 Rust 对齐', () => {
  test('方法常量与 method.rs 逐字一致，且都在 ALL_METHODS 里', async () => {
    const source = await rust('method.rs')
    const all = /pub const ALL_METHODS: &\[&str\] = &\[([\s\S]*?)\];/.exec(source)?.[1] ?? ''
    for (const name of ['AGENT_PROFILE_SET_AVATAR', 'AGENT_PROFILE_CLEAR_AVATAR'] as const) {
      const wire = new RegExp(`pub const ${name}: &str = "([^"]+)"`).exec(source)?.[1]
      expect(wire === undefined).toBe(false)
      expect(METHOD[name]).toBe(wire as string)
      expect(all.includes(name)).toBe(true)
    }
  })

  test('源图字节上限与 agent.rs 一致', async () => {
    const source = await rust('agent.rs')
    expect(/pub const AVATAR_SOURCE_MAX_BYTES: usize = 10 \* 1024 \* 1024;/.test(source)).toBe(true)
    expect(AVATAR_SOURCE_MAX_BYTES).toBe(10 * 1024 * 1024)
  })

  test('storageUnavailable 与 ErrorReason 一致', async () => {
    const source = await rust('error.rs')
    expect(source.includes('StorageUnavailable')).toBe(true)
  })

  test('裁剪框字段与 agent.rs 的 AvatarCrop / ProfileAvatarSetParams.crop 一致', async () => {
    const source = await rust('agent.rs')
    const crop = /pub struct AvatarCrop \{([\s\S]*?)\}/.exec(source)?.[1] ?? ''
    expect([...crop.matchAll(/pub (\w+): f64,/g)].map((match) => match[1])).toEqual(['x', 'y', 'size'])
    expect(/pub struct ProfileAvatarSetParams[\s\S]*?pub crop: Option<AvatarCrop>,/.test(source)).toBe(true)
  })
})
