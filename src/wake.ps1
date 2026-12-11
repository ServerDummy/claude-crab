# "Hey Claude" listener for the taskbar crab. Fully offline: the Windows speech engine finds where speech starts
# and stops (and spots "hey claude" early, so the crab's ears go up while you're still talking); each short
# utterance goes to a local Whisper model kept loaded in whisper-server (~0.3 s) to transcribe.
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
$Server = Join-Path $PSScriptRoot 'whisper-server\whisper-server.exe'
$ServerUrl = 'http://127.0.0.1:43218/inference'
# The crab writes followup.txt (unix ms the window closes) after a spoken reply. A sentence that began
# before then counts, so allow for its length.
function Follow-Up-Open {
  $f = Join-Path $PSScriptRoot 'followup.txt'
  if (-not (Test-Path $f)) { return $false }
  $until = 0L
  if (-not [long]::TryParse((Get-Content $f -Raw).Trim(), [ref]$until)) { return $false }
  return [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() -lt $until + 6000
}
$script:Early = $false # this utterance already opened the box ("hey claude" spotted while still talking)
# Keep the model loaded: a fresh whisper-cli reloads 148 MB per utterance, 0.8 s warm and ~6 s when it's been
# evicted from memory.
$running = $false
try { $c = New-Object Net.Sockets.TcpClient; $c.Connect('127.0.0.1', 43218); $c.Close(); $running = $true } catch {}
if ((Test-Path $Server) -and -not $running) { # it can outlive a crab restart: reuse that one
  Start-Process $Server -ArgumentList "-m `"$Model`" --host 127.0.0.1 --port 43218 -t 8 -bs 1 -bo 1 -nf -ac 0" -WindowStyle Hidden | Out-Null
}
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
  if ($secs -lt 0.5 -or $secs -gt 30) { return '' }
  $fs = [IO.File]::Create($Clip)
  try { $result.Audio.WriteToWaveStream($fs) } finally { $fs.Dispose() }
  $text = (curl.exe -s -m 8 -F "file=@$Clip" -F response_format=text $ServerUrl 2>$null) -join ' '
  if ($LASTEXITCODE -ne 0) {
    # server not up (yet): one-shot whisper, greedy, no retries, short audio window
    $text = (& $Whisper -m $Model -f $Clip -nt -np -t 8 -bs 1 -bo 1 -nf -ac 0 2>$null) -join ' '
  }
  # Whisper's markers for non-speech, e.g. [BLANK_AUDIO], (music)
  ($text -replace '\[[^\]]*\]|\([^\)]*\)', '').Trim()
}

function New-Engine {
  $e = New-Object "$R.SpeechRecognitionEngine" (New-Object Globalization.CultureInfo 'en-US')
  $e.LoadGrammar((New-Object "$R.DictationGrammar")) # anything: we only want the utterance boundaries
  # The wake phrase as a tiny grammar: Windows matches it reliably mid-sentence, unlike its dictation guesses.
  $gb = New-Object "$R.GrammarBuilder"
  $gb.Append((New-Object "$R.Choices" (, [string[]]@('hey claude', 'hi claude', 'okay claude', 'hey cloud'))))
  $gb.AppendWildcard()
  $g = New-Object "$R.Grammar" $gb
  $g.Name = 'wake'
  $e.LoadGrammar($g)
  $e.EndSilenceTimeout = [TimeSpan]::FromMilliseconds(1500)
  $e.EndSilenceTimeoutAmbiguous = [TimeSpan]::FromMilliseconds(2000)
  if ($Wav) { $e.SetInputToWaveFile($Wav) } else { $e.SetInputToDefaultAudioDevice() }
  Register-ObjectEvent $e SpeechHypothesized -SourceIdentifier guess | Out-Null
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
    if ($ev.SourceIdentifier -eq 'guess') {
      $g = $ev.SourceEventArgs.Result
      if (-not $script:Early -and $g.Grammar.Name -eq 'wake' -and $g.Confidence -ge 0.4 -and $g.Text -match 'claude|cloud') {
        $script:Early = $true
        Send 'wake' # ears up now; Whisper confirms when the sentence ends
      }
      continue
    }
    if ($ev.SourceIdentifier -eq 'done') { if ($Wav) { exit } else { throw 'recognizer stopped' } }
    return Get-Text $ev.SourceEventArgs.Result
  }
  $null
}

while ($true) {
  try {
    $e = New-Engine
    while ($true) {
      $script:Early = $false
      $text = Next-Utterance 3600
      $opened = $script:Early # (not $early: PowerShell names ignore case, that IS $script:Early)
      $script:Early = $false
      if ($null -eq $text) { if ($opened) { Send 'ask:' }; continue }
      $woke = $text -match $WakeWords
      Write-Heard $text $woke
      if (-not $woke -and (Follow-Up-Open) -and ($text -split '\s+' | Where-Object { $_ -match '\w' }).Count -ge 2) {
        # Conversation mode: the crab just answered out loud and is waiting for a reply, no "Hey Claude" needed.
        Send "ask:$($text.Trim())"
        continue
      }
      if (-not $woke) { if ($opened) { Send 'ask:' }; continue } # false alarm: close the box again
      if (-not $opened) { Send 'wake' }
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
