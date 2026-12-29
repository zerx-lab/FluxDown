/** 插件的名称、标题是不可信的数据：放进单行位置时合并换行与连续空白。 */
export const oneLine = (value: string): string => value.replace(/\s+/g, " ").trim();
