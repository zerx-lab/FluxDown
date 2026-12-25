// 翻译函数的类型：纯逻辑模块只依赖这里，不引入翻译目录与 React 运行时。

export type Params = Readonly<Record<string, string | number>>

export type TFunction = (key: string, params?: Params) => string
