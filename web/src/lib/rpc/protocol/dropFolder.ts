// daemon.dropFolder.* — paths are host-owned and never submitted by a client.
export interface DropFolderQuery {
  before?: number | null
}

export interface DropFolderConfigure {
  generation: number
  enabled: boolean
  btEnabled: boolean
  confirmBt: boolean
}

export interface DropFolderRetry {
  generation: number
  taskId: string
  revision: number
}

export interface DropFolderResult {
  file: string
  line: number
  code: string
}

export interface DropFolderRejection {
  file?: string
  line?: number
  taskId: string
  revision: number
  code: string
}

export interface DropFolderStatus {
  available: boolean
  input: string
  output: string
  generation: number
  enabled: boolean
  btEnabled: boolean
  rulesEnabled: boolean
  scanning: boolean
  scanId: number
  issue: string
  created: number
  duplicates: number
  failed: number
  waiting: number
  results: DropFolderResult[]
  rejections: DropFolderRejection[]
  nextBefore: number | null
}
