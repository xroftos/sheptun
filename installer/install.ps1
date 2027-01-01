# Установка Шептуна (sheptun) на VK Капсулу — Windows, напрямую через adb.
# Без веб-мастера: скачивает архив релиза, распаковывает и заливает на колонку.
# Одной строкой:
#   irm https://raw.githubusercontent.com/xroftos/sheptun/main/installer/install.ps1 | iex
# Предусловия: джейлбрейк capsula-jb (root adb), adb по сети на колонке (порт 5555),
# на компьютере — adb в PATH (Android Platform Tools).
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$repo = if ($env:JARVIS_REPO) { $env:JARVIS_REPO } else { 'xroftos/sheptun' }
$zipName = 'sheptun-capsule-arm64.zip'

function Fail($msg) { Write-Host "ОШИБКА: $msg" -ForegroundColor Red; exit 1 }

if (-not (Get-Command adb -ErrorAction SilentlyContinue)) {
    Fail "нет adb. Установите Android Platform Tools и добавьте adb.exe в PATH: https://developer.android.com/tools/releases/platform-tools"
}

# ---------- колонка видна и отвечает? ----------
$devs = @(& adb devices 2>$null | Select-Object -Skip 1 |
    ForEach-Object { ($_ -split "`t")[0] } |
    Where-Object { ($_ -split "`t").Count -ge 2 -and ($_ -split "`t")[1] -eq 'device' })
if ($env:ANDROID_SERIAL) {
    $ADB = @('adb', '-s', $env:ANDROID_SERIAL)
} elseif ($devs.Count -eq 0) {
    Fail "adb не видит колонку. Подключитесь: adb connect <IP-капсулы>:5555 (или USB-кабелем)"
} elseif ($devs.Count -eq 1) {
    $ADB = @('adb', '-s', $devs[0])
} else {
    # Несколько устройств: ищем капсулу по маркеру /data/overlay/upper, иначе спрашиваем.
    $caps = @($devs | Where-Object { (& adb -s $_ shell 'test -d /data/overlay/upper' 2>$null); $LASTEXITCODE -eq 0 })
    if ($caps.Count -eq 1) {
        $ADB = @('adb', '-s', $caps[0])
        Write-Host "Капсула найдена: $($caps[0])"
    } else {
        Write-Host 'Найдено несколько устройств:'
        $list = if ($caps.Count -gt 0) { $caps } else { $devs }
        for ($i = 0; $i -lt $list.Count; $i++) {
            $model = (& adb -s $list[$i] shell 'getprop ro.product.model' 2>$null) -join ''
            Write-Host ("  {0}) {1} {2}" -f ($i+1), $list[$i], $(if ($model) { "($model)" } else { '' }))
        }
        $choice = Read-Host "Какое поставить? Введи номер [1-$($list.Count)]"
        $idx = 0; $ok = [int]::TryParse($choice, [ref]$idx)
        if (-not $ok -or $idx -lt 1 -or $idx -gt $list.Count) {
            Fail "не выбрано устройство. Укажите его и повторите: ANDROID_SERIAL=<ip>:5555"
        }
        $ADB = @('adb', '-s', $list[$idx-1])
        Write-Host "Выбрано: $($list[$idx-1])"
    }
}
# ---------- далее везде $ADB вместо adb ----------

# ---------- скачиваем сборку ----------
$dir = Join-Path $env:TEMP ('sheptun-install-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $dir | Out-Null
Write-Host "Скачиваю сборку Шептуна из Releases ($repo)…"
$zip = Join-Path $dir $zipName
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/$repo/releases/latest/download/$zipName" -OutFile $zip
Expand-Archive -Path $zip -DestinationPath (Join-Path $dir 'files') -Force
if (-not (Test-Path (Join-Path $dir 'files\jarvisd'))) { Fail "в архиве нет jarvisd" }

$D = '/data/opt/jarvisd'
$OVER = '/data/overlay/upper'

# ---------- файлы ----------
Write-Host ">> ставлю файлы в $D …"
& $ADB shell "mkdir -p $D $OVER/etc/init.d"
if ($LASTEXITCODE -ne 0) { Fail "не создались каталоги (root adb есть?)" }
& $ADB push "$dir\files\." "$D/"
if ($LASTEXITCODE -ne 0) { Fail "не залились файлы" }
& $ADB shell "chmod 755 $D/jarvisd $D/jarvis-supervisor $D/jarvisd.sh"

# ---------- автозапуск (хук в затенённом штатном S98selfcheck.sh) ----------
Write-Host ">> ставлю автозапуск (ждёт, пока Маруся откроет микрофон) …"
$hookLocal = Join-Path $dir 'S98selfcheck.hook'
$hook = @"

# sheptun: автозапуск Джарвиса (хук в затенённом штатном скрипте).
ready() { netstat -tnp 2>/dev/null | grep -q "ESTABLISHED.*voice-agent"; }
# Маруся закончила инициализацию аудио: pulseaudio открыл аппаратный микрофон
# (state: RUNNING в /proc/asound/card0/pcm0c/sub0). Раньше нельзя: наш поток
# застревал и микрофон молчал до перезагрузки.
audio_ready() { grep -q RUNNING /proc/asound/card0/pcm0c/sub0/status 2>/dev/null; }
start_jarvis() {
  [ -x $D/jarvisd.sh ] || return 0
  if [ -f $D/no-alice ]; then
    # Маруся не поднята (S97 затенён): ждём только открытия микрофона pulseaudio.
    i=0; while [ `$i -lt 15 ] && ! audio_ready; do sleep 2; i=`$((i+1)); done
    sleep 2; $D/jarvisd.sh boot
    return
  fi
  i=0; while [ `$i -lt 25 ] && ! ready; do sleep 2; i=`$((i+1)); done
  i=0; while [ `$i -lt 15 ] && ! audio_ready; do sleep 2; i=`$((i+1)); done
  sleep 5; $D/jarvisd.sh boot
}
case "`$1" in
  start) start_jarvis & ;;
  stop)  [ -x $D/jarvisd.sh ] && $D/jarvisd.sh stop ;;
esac
"@
[IO.File]::WriteAllText($hookLocal, $hook.Replace("`r`n", "`n"))
& $ADB push $hookLocal /data/local/tmp/S98hook | Out-Null
& $ADB shell "cp /rom/etc/init.d/S98selfcheck.sh $OVER/etc/init.d/S98selfcheck.sh 2>/dev/null || cp /etc/init.d/S98selfcheck.sh $OVER/etc/init.d/S98selfcheck.sh"
& $ADB shell "cat /data/local/tmp/S98hook >> $OVER/etc/init.d/S98selfcheck.sh && rm -f /data/local/tmp/S98hook"
& $ADB shell "chmod 755 $OVER/etc/init.d/S98selfcheck.sh"
& $ADB shell "rm -f $OVER/etc/init.d/S98jarvisd"
& $ADB shell 'sync'

Write-Host ''
Write-Host 'Установлено:'
Write-Host "  файлы Джарвиса : $D"
Write-Host "  автозапуск     : $OVER/etc/init.d/S98selfcheck.sh (хук, работает с перезагрузкой)"
Write-Host ''
Write-Host 'Первый запуск (ручной):'
Write-Host "  adb shell '$D/jarvisd.sh start'"
Write-Host "  adb shell 'tail -f /tmp/jarvisd/jarvisd.log'"
Write-Host ''
Write-Host "Откат/удаление: adb shell '$D/jarvisd.sh uninstall'"
Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
