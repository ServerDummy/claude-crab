# Sets the Telegram bot's profile photo to the crab's current look. The crab renders a BMP; this converts it to
# JPEG and calls setMyProfilePhoto. The bot token is read from OpenClaw's store at call time and only ever held in
# memory: never printed, logged or put on a command line.
param([Parameter(Mandatory)][string]$Bmp)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Net.Http
$jpg = [IO.Path]::ChangeExtension($Bmp, '.jpg')
$img = [Drawing.Image]::FromFile($Bmp)
try { $img.Save($jpg, [Drawing.Imaging.ImageFormat]::Jpeg) } finally { $img.Dispose() }

$home_ = Join-Path $env:USERPROFILE '.openclaw-crab'
# The Telegram channel's botToken names its secret-store entry; read just that one value.
$read = @'
import json, sqlite3, sys
cfg = json.load(open(sys.argv[1], encoding='utf-8'))
ref = cfg['channels']['telegram']['botToken']
db = sqlite3.connect('file:' + sys.argv[2] + '?mode=ro', uri=True)
row = db.execute('select value from secret_store_entries where name = ? and deleted_at_ms is null', (ref['id'],)).fetchone()
print(row[0] if row else '')
'@
$token = (& python -I -c $read (Join-Path $home_ 'openclaw.json') (Join-Path $home_ 'state\openclaw.sqlite')).Trim()
if ($token -notmatch '^\d+:[\w-]{20,}$') { throw 'no Telegram bot token in the OpenClaw store' }

$client = New-Object Net.Http.HttpClient
try {
  $form = New-Object Net.Http.MultipartFormDataContent
  $form.Add((New-Object Net.Http.StringContent('{"type":"static","photo":"attach://crab"}')), 'photo')
  $file = New-Object Net.Http.ByteArrayContent(, [IO.File]::ReadAllBytes($jpg))
  $file.Headers.ContentType = 'image/jpeg'
  $form.Add($file, 'crab', 'crab.jpg')
  $res = $client.PostAsync("https://api.telegram.org/bot$token/setMyProfilePhoto", $form).Result
  $body = $res.Content.ReadAsStringAsync().Result
  if (-not $res.IsSuccessStatusCode) { throw "Telegram said $([int]$res.StatusCode): $body" }
  'ok'
} finally { $client.Dispose(); Remove-Item $jpg -ErrorAction SilentlyContinue }
