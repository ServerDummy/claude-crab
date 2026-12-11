# "Hey Claude" listener for the taskbar crab. Fully offline: the Windows speech engine only finds where speech
# starts and stops; each short utterance goes to a local Whisper model (whisper.cpp) to transcribe.
# Prints "wake" when it hears the phrase, then "ask:<question>" ("ask:" if nothing followed).
# "Hey Claude, <question>" in one breath works too. Exits when the crab (-Parent) exits.
# -Wav <file> runs the same flow on a recording instead of the mic, for testing.
param([int]$Parent = 0, [string]$Wav = '')
Add-Type -AssemblyName System.Speech
$R = 'System.Speech.Recognition'
$Whisper = Join-Path $PSScriptRoot 'whisper\whisper-cli.exe'
$Model = Join-Path $PSScriptRoot 'whisper\ggml-base.en.bin'
$Clip = Join-Path $env:TEMP "crab-utterance-$PID.wav"
$Log = if ($Wav) { $null } else { Join-Path $PSScriptRoot 'wake.log' }
# Whisper usually spells it right; the variants catch accents and fast speech.
$WakeWords = '^\W*(hey|hi|hay|okay|ok|a)\W+(claude|cloud|clod|clawed|claud|clyde|klaud|clawd)\b\W*'

function Send($s) { [Console]::Out.WriteLine($s); [Console]::Out.Flush() }

function Write-Heard($text, $woke) {
  if (-not $Log -or -not $text) { return }
  $line = '{0:MM-dd HH:mm:ss} {1} {2}' -f (Get-Date), $(if ($woke) { 'WAKE' } else { '    ' }), $text
  $old = @(if (Test-Path $Log) { Get-Content $Log -Tail 199 })
  Set-Content $Log ($old + $line) -Encoding UTF8
}

# Utterance audio -> text with Whisper. Skips blips and long monologues (calls, videos) to save CPU.
function Get-Text($result) {
  if (-not $result -or -not $result.Audio) { return '' }
  $secs = $result.Audio.Duration.TotalSeconds
  if ($secs -lt 0.5 -or $secs -gt 12) { return '' }
  $fs = [IO.File]::Create($Clip)
  try { $result.Audio.WriteToWaveStream($fs) } finally { $fs.Dispose() }
  $text = (& $Whisper -m $Model -f $Clip -nt -np -t 8 -bs 1 -bo 1 -nf -ac 768 2>$null # greedy, no retries, short audio window: ~0.6 s) -join ' '
  # Whisper's markers for non-speech, e.g. [BLANK_AUDIO], (music)
  ($text -replace '\[[^\]]*\]|\([^\)]*\)', '').Trim()
}

function New-Engine {
  $e = New-Object "$R.SpeechRecognitionEngine" (New-Object Globalization.CultureInfo 'en-US')
  $e.LoadGrammar((New-Object "$R.DictationGrammar")) # anything: we only want the utterance boundaries
  $e.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(500)
  $e.EndSilenceTimeoutAmbiguous = [TimeSpan]::FromMilliseconds(700)
  if ($Wav) { $e.SetInputToWaveFile($Wav) } else { $e.SetInputToDefaultAudioDevice() }
  Register-ObjectEvent $e SpeechRecognized -SourceIdentifier heard | Out-Null
  Register-ObjectEvent $e SpeechRecognitionRejected -SourceIdentifier heard2 | Out-Null # mumbled = still speech
  Register-ObjectEvent $e RecognizeCompleted -SourceIdentifier done | Out-Null
  $e.RecognizeAsync([System.Speech.Recognition.RecognizeMode]::Multiple)
  $e
}

# Next utterance's text, or $null after $timeout seconds of nothing. Exits when the crab or the test file is gone.
function Next-Utterance($timeout) {
  $until = (Get-Date).AddSeconds($timeout)
  while ((Get-Date) -lt $until) {
    $ev = Wait-Event -Timeout 2
    if ($Parent -and -not (Get-Process -Id $Parent -ErrorAction SilentlyContinue)) { exit }
    if (-not $ev) { continue }
    Remove-Event -EventIdentifier $ev.EventIdentifier
    if ($ev.SourceIdentifier -eq 'done') { if ($Wav) { exit } else { throw 'recognizer stopped' } }
    return Get-Text $ev.SourceEventArgs.Result
  }
  $null
}

while ($true) {
  try {
    $e = New-Engine
    while ($true) {
      $text = Next-Utterance 3600
      if ($null -eq $text) { continue }
      $woke = $text -match $WakeWords
      Write-Heard $text $woke
      if (-not $woke) { continue }
      Send 'wake'
      $rest = ($text -replace $WakeWords, '').Trim()
      if (($rest -split '\s+' | Where-Object { $_ }).Count -lt 2) {
        # Just the phrase: the question comes next.
        $rest = Next-Utterance 7
        Write-Heard $rest $false
      }
      Send "ask:$rest"
    }
  } catch {
    if ($Wav) { throw }
    # No microphone (or it was unplugged): wait and try again.
    Get-EventSubscriber | Unregister-Event
    Get-Event | Remove-Event
    if ($Parent -and -not (Get-Process -Id $Parent -ErrorAction SilentlyContinue)) { exit }
    Start-Sleep -Seconds 10
  }
}
