# Launches the app and saves a screenshot of the primary screen. Fails if the window doesn't open or
# the app exits early.
#
# Usage: screenshot.ps1 -Exe EXECUTABLE -Out OUTPUT.png
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $Out
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms

$errorLog = New-TemporaryFile
$app = Start-Process -FilePath $Exe -PassThru -RedirectStandardError $errorLog

function Assert-Running {
    $app.Refresh()
    if ($app.HasExited) {
        Get-Content $errorLog | Write-Host
        throw "The app exited with code $($app.ExitCode)."
    }
}

try {
    $deadline = (Get-Date).AddSeconds(60)
    do {
        if ((Get-Date) -gt $deadline) {
            throw 'The window did not open within 60 seconds.'
        }
        Start-Sleep -Milliseconds 500
        Assert-Running
    } until ($app.MainWindowTitle -eq 'QMK-8051 Flash Tool')
    Start-Sleep -Seconds 3

    $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bitmap = [System.Drawing.Bitmap]::new($bounds.Width, $bounds.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
    $bitmap.Save([System.IO.Path]::GetFullPath($Out, $PWD.Path), [System.Drawing.Imaging.ImageFormat]::Png)
    Assert-Running
} finally {
    if (-not $app.HasExited) {
        $app.Kill()
    }
}
