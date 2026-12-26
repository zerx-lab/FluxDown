import type { BadgeTone } from '../../../../../ui'

/** 动作 / 处置小标签配色（GPUI `action_chip`）：封禁危险色，限速 / 停止上传 / 执行警示色，放行成功色，其余中性。 */
export function actionTone(action: string): BadgeTone {
  switch (action) {
    case 'ban':
    case 'banned':
      return 'destructive'
    case 'choke':
    case 'throttle':
    case 'enforce':
      return 'warning'
    case 'allow':
      return 'success'
    default:
      return 'neutral'
  }
}
