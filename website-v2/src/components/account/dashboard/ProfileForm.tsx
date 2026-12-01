import { useRef, useState, type ChangeEvent, type SubmitEvent } from "react";
import { accountApi, accountErrorText, type AccountResult } from "@/lib/account/client";
import { AVATAR_SOURCE_MAX_BYTES, type AvatarCropRegion } from "@/lib/account/avatar";
import { AvatarImageError, prepareAvatar } from "@/lib/account/avatar-image";
import type { AccountMe } from "@/lib/account/types";
import Avatar from "./Avatar";
import AvatarCropDialog from "./AvatarCropDialog";
import type { DashboardCtx } from "./context";
import { charCount, textOrDash } from "./format";
import { Clip, ErrorLine, Panel, Spinner, StatusLine, SubHead, TextField } from "./ui";

const NICKNAME_MAX = 32;

/** 昵称与头像修改;成功后用响应里的 `AccountMe` 替换上下文。 */
export default function ProfileForm({ ctx }: { ctx: DashboardCtx }) {
  const { me, t, lang, guard, setMe } = ctx;
  const p = t.security.profile;
  const [nickname, setNickname] = useState(me.nickname);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const fileInput = useRef<HTMLInputElement>(null);
  const [cropFile, setCropFile] = useState<File | null>(null);
  const [avatarBusy, setAvatarBusy] = useState<"uploading" | "removing" | null>(null);
  const [avatarError, setAvatarError] = useState<string | null>(null);
  const [avatarDone, setAvatarDone] = useState<string | null>(null);

  const trimmed = nickname.trim();
  const unchanged = trimmed === me.nickname;

  async function submit(e: SubmitEvent<HTMLFormElement>) {
    e.preventDefault();
    if (busy || unchanged) return;
    const length = charCount(trimmed);
    if (length < 1 || length > NICKNAME_MAX) {
      setError(p.nicknameInvalid);
      setSaved(false);
      return;
    }
    setBusy(true);
    setError(null);
    setSaved(false);
    const res = await accountApi<AccountMe>("me/nickname", { method: "PUT", body: { nickname: trimmed } });
    setBusy(false);
    if (!res.ok) {
      if (!guard(res)) setError(accountErrorText(lang, res.code));
      return;
    }
    setMe(res.data);
    setNickname(res.data.nickname);
    setSaved(true);
  }

  /** 选文件 → 本地体积预检 → 打开裁剪对话框;取消什么都不发。 */
  function pickAvatar(e: ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    e.target.value = "";
    if (!file || avatarBusy) return;
    setAvatarError(null);
    setAvatarDone(null);
    if (file.size === 0 || file.size > AVATAR_SOURCE_MAX_BYTES) {
      setAvatarError(p.avatarInvalid);
      return;
    }
    setCropFile(file);
  }

  async function uploadAvatar(region: AvatarCropRegion) {
    const file = cropFile;
    setCropFile(null);
    if (!file || avatarBusy) return;
    setAvatarBusy("uploading");
    let image: Blob;
    try {
      image = await prepareAvatar(file, region);
    } catch (err) {
      setAvatarBusy(null);
      if (!(err instanceof AvatarImageError)) throw err;
      setAvatarError(p.avatarInvalid);
      return;
    }
    const res = await accountApi<AccountMe>("me/avatar", { method: "PUT", body: image });
    finishAvatar(res, p.avatarUpdated);
  }

  async function removeAvatar() {
    if (avatarBusy) return;
    setAvatarBusy("removing");
    setAvatarError(null);
    setAvatarDone(null);
    finishAvatar(await accountApi<AccountMe>("me/avatar", { method: "DELETE" }), p.avatarRemoved);
  }

  function finishAvatar(res: AccountResult<AccountMe>, done: string) {
    setAvatarBusy(null);
    if (!res.ok) {
      if (!guard(res)) setAvatarError(accountErrorText(lang, res.code));
      return;
    }
    setMe(res.data);
    setAvatarDone(done);
  }

  const avatarLabel = avatarBusy === "uploading" ? p.avatarUploading : avatarBusy === "removing" ? p.avatarRemoving : null;

  return (
    <div className="space-y-5">
      <SubHead title={p.heading} />
      <Panel className="space-y-5 p-4 sm:p-5">
        <div className="flex max-w-[440px] flex-col gap-3">
          <p className="text-[13px] font-medium">{p.avatar}</p>
          <div className="flex items-center gap-4">
            <Avatar url={me.avatarUrl} name={me.nickname} className="size-16 text-2xl" />
            <div className="flex flex-wrap gap-2">
              <button
                type="button"
                disabled={avatarBusy !== null}
                onClick={() => fileInput.current?.click()}
                className="btn btn-secondary btn-sm disabled:opacity-50"
              >
                {avatarBusy === "uploading" && <Spinner size={14} />}
                {p.avatarChange}
              </button>
              {me.avatarUrl && (
                <button
                  type="button"
                  disabled={avatarBusy !== null}
                  onClick={() => void removeAvatar()}
                  className="btn btn-secondary btn-sm disabled:opacity-50"
                >
                  {avatarBusy === "removing" && <Spinner size={14} />}
                  {p.avatarRemove}
                </button>
              )}
            </div>
          </div>
          <input
            ref={fileInput}
            type="file"
            accept="image/*"
            className="hidden"
            tabIndex={-1}
            onChange={pickAvatar}
          />
          <p className="text-[13px] text-muted">{p.avatarHint}</p>
          <ErrorLine text={avatarError} />
          <StatusLine text={avatarLabel ?? avatarDone} />
          <AvatarCropDialog
            file={cropFile}
            p={p}
            onCancel={() => setCropFile(null)}
            onInvalid={() => {
              setCropFile(null);
              setAvatarError(p.avatarInvalid);
            }}
            onConfirm={(region) => void uploadAvatar(region)}
          />
        </div>
        <form onSubmit={(e) => void submit(e)} noValidate className="flex max-w-[440px] flex-col gap-5">
          <TextField
            id="sec-nickname"
            label={p.nickname}
            hint={p.nicknameHint}
            error={error}
            value={nickname}
            autoComplete="nickname"
            onChange={(e) => {
              setNickname(e.target.value);
              setError(null);
              setSaved(false);
            }}
          />
          <div>
            <p className="mb-2 text-[13px] font-medium">{p.email}</p>
            <p className="text-sm text-muted">
              <Clip text={textOrDash(me.email)} />
            </p>
          </div>
          <div>
            <button type="submit" disabled={busy || unchanged} className="btn btn-primary disabled:opacity-50">
              {busy && <Spinner />}
              {busy ? p.saving : p.save}
            </button>
            <StatusLine text={saved ? p.saved : null} />
          </div>
        </form>
      </Panel>
    </div>
  );
}
