# 配布用の exe を作る。
# (このファイルは BOM つきの UTF-8 で保存する。BOM が無いと Windows PowerShell 5.1 が
#  日本語のコメントを読み違えて、コメントの次の行が消えることがある)
#   powershell -ExecutionPolicy Bypass -File scripts\build_release.ps1
#
# そのままビルドすると、exe の中に、ビルドしたパソコンのフォルダの場所
# (C:\Users\<ユーザー名>\.cargo\... など)が文字として残る。
# 配布物に作った人のユーザー名が入らないように、場所を置き換えてからビルドする。
# 残りの引数は、そのまま tauri build に渡す(例: --features autostart)。
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE ".cargo" }
$rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE ".rustup" }
$flags = @(
    "--remap-path-prefix=$cargoHome=cargo",
    "--remap-path-prefix=$rustupHome=rustup",
    "--remap-path-prefix=$root=tstreamerfinder",
    "--remap-path-prefix=$env:USERPROFILE=home"
)
# 場所に空白があっても分かれないように、区切りは 0x1f にする(CARGO_ENCODED_RUSTFLAGS の決まり)
$env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
Set-Location $root
# npx.cmd を名指しで呼ぶ。ただの npx だと PowerShell 用の npx.ps1 が選ばれ、
# npx.ps1 は呼ばれた行を自分の中でもう一度読み直すので、ここの変数(引数)が届かない。
$rest = @($args | ForEach-Object { "$_" })
& npx.cmd tauri build --no-bundle @rest
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
