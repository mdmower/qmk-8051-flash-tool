# Launches the app and saves a screenshot of its window, even if another window covers it. Fails if
# the window doesn't open or the app exits early.
#
# Usage: screenshot.ps1 -Exe EXECUTABLE -Out OUTPUT.png
param(
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $Out
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type -Namespace Native -Name User32 -MemberDefinition @'
[StructLayout(LayoutKind.Sequential)]
public struct RECT { public int Left, Top, Right, Bottom; }

[DllImport("user32.dll")]
public static extern bool GetWindowRect(IntPtr window, out RECT rect);

[DllImport("user32.dll")]
public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
'@

# PrintWindow needs this flag to capture Direct3D content.
$PW_RENDERFULLCONTENT = 2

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

    $window = $app.MainWindowHandle
    $rect = New-Object 'Native.User32+RECT'
    if (-not [Native.User32]::GetWindowRect($window, [ref] $rect)) {
        throw 'GetWindowRect failed.'
    }
    $bitmap = [System.Drawing.Bitmap]::new(
        $rect.Right - $rect.Left,
        $rect.Bottom - $rect.Top,
        [System.Drawing.Imaging.PixelFormat]::Format32bppRgb)
    $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
    $dc = $graphics.GetHdc()
    $printed = [Native.User32]::PrintWindow($window, $dc, $PW_RENDERFULLCONTENT)
    $graphics.ReleaseHdc($dc)
    if (-not $printed) {
        throw 'PrintWindow failed.'
    }
    $bitmap.Save([System.IO.Path]::GetFullPath($Out, $PWD.Path), [System.Drawing.Imaging.ImageFormat]::Png)
    Assert-Running
} finally {
    if (-not $app.HasExited) {
        $app.Kill()
    }
}
