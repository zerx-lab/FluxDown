const remoteCodes: Record<string, string> = {
  remoteExpired: 'remoteErrorExpired',
  remoteChallengeExpired: 'remoteErrorChallengeExpired',
  sftpHostKeyRequired: 'remoteErrorHostKeyRequired',
  sftpHostKeyChanged: 'remoteErrorHostKeyChanged',
  remoteAuth: 'remoteErrorAuth',
  remoteProxyAuth: 'remoteErrorProxyAuth',
  remoteConnection: 'remoteErrorConnection',
  remoteTls: 'remoteErrorTls',
  remoteChanged: 'remoteErrorChanged',
  remoteUnsafe: 'remoteErrorUnsafe',
  remoteLimit: 'remoteErrorLimit',
  remoteTimeout: 'remoteErrorTimeout',
  remoteRestartRequired: 'remoteErrorRestartRequired',
  remoteCancelled: 'remoteErrorCancelled',
  folderRemounted: 'remoteErrorFolderRemounted',
  folderVolumeUnsupported: 'remoteErrorFolderVolume',
}

export function remoteErrorKey(code?: string) {
  return code && Object.hasOwn(remoteCodes, code) ? remoteCodes[code] : undefined
}
