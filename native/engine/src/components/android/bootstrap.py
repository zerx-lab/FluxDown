# 由 components/android/mod.rs 以 `python3 -P -c` 运行：argv[1] 是 yt-dlp，其后是它的参数。
# yt-dlp 会启动 ffmpeg 与 qjs，它们同样不能直接执行，也各有自己的动态库目录。
import os
import runpy
import shutil
import subprocess
import sys

ROOT = os.environ["FLUXDOWN_BIN"]
LINKER = os.environ.get("FLUXDOWN_LINKER")
PYTHON_LIB = os.environ["LD_LIBRARY_PATH"]
FFMPEG_LIB = os.environ["FLUXDOWN_FFMPEG_LIB"]

popen_init = subprocess.Popen.__init__


def start(self, args, *rest, **options):
    env = dict(options.get("env") or os.environ)
    # Python 的动态库只给自己带的程序用，免得盖掉系统程序要的同名库。
    env.pop("LD_LIBRARY_PATH", None)
    if isinstance(args, (list, tuple)) and args and not options.get("shell"):
        tool = shutil.which(args[0])
        if tool and os.path.abspath(tool).startswith(ROOT + os.sep):
            name = os.path.basename(tool)
            env["LD_LIBRARY_PATH"] = FFMPEG_LIB if name in ("ffmpeg", "ffprobe") else PYTHON_LIB
            args = [*([LINKER] if LINKER else []), tool, *args[1:]]
    options["env"] = env
    popen_init(self, args, *rest, **options)


subprocess.Popen.__init__ = start
sys.argv = sys.argv[1:]
# 运行中 Python 会反复按路径读这个 zip；经已打开的文件读，期间更新 yt-dlp 不影响这一次。
runpy.run_path(f"/proc/self/fd/{os.open(sys.argv[0], os.O_RDONLY)}", run_name="__main__")
