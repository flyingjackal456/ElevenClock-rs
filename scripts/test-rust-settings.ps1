# Development-only native Settings harness; never part of the installed app.
# Drives the real window with the Windows input queue and reads the real controls:
# structure, tab order and mnemonics, live preview (including the ISO year boundary),
# format errors, Apply persistence, Cancel, close-to-background, second-launch focus
# and Exit. It saves and restores the current user's preferences file.
param(
    [string]$Executable = 'target/x86_64-pc-windows-msvc/release/elevenclock-rs.exe',
    [string]$OutputDirectory = 'native-evidence',
    [int]$ExpectedDpi = 0,
    [ValidateSet('Window', 'Escape', 'Enter', 'Mnemonic')]
    [string]$CloseGesture = 'Window'
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class SettingsNative {
    public delegate bool EnumProc(IntPtr window, IntPtr parameter);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc callback, IntPtr parameter);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowTextW(IntPtr window, StringBuilder text, int count);
    // The process' visible Settings window, found by title. A visible overlay can be
    // the process' MainWindowHandle, so that property cannot identify Settings.
    public static IntPtr Settings(int process) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((window, parameter) => {
            uint owner; GetWindowThreadProcessId(window, out owner);
            if (owner != (uint)process || !IsWindowVisible(window)) return true;
            var title = new StringBuilder(256); GetWindowTextW(window, title, title.Capacity);
            if (title.ToString() == "ElevenClock-rs Settings") { found = window; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)]
    public struct GuiInfo {
        public int Size, Flags;
        public IntPtr Active, Focus, Capture, MenuOwner, MoveSize, Caret;
        public Rect CaretRect;
    }
    [StructLayout(LayoutKind.Sequential)] public struct Keyboard { public ushort Key, Scan; public uint Flags, Time; public IntPtr Extra; }
    [StructLayout(LayoutKind.Explicit, Size = 40)]
    public struct Input { [FieldOffset(0)] public uint Type; [FieldOffset(8)] public Keyboard Keyboard; }
    [DllImport("user32.dll")] static extern uint SendInput(uint count, Input[] inputs, int size);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr window, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern IntPtr GetDlgItem(IntPtr dialog, int id);
    [DllImport("user32.dll")] public static extern IntPtr GetNextDlgTabItem(IntPtr dialog, IntPtr control, bool previous);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr control);
    [DllImport("user32.dll")] public static extern bool IsWindowEnabled(IntPtr window);
    [DllImport("user32.dll")] static extern bool OpenClipboard(IntPtr owner);
    [DllImport("user32.dll")] static extern bool EmptyClipboard();
    [DllImport("user32.dll")] static extern bool CloseClipboard();
    // Windows PowerShell 5.1 Set-Clipboard rejects both null and empty strings.
    public static void ClearClipboard() {
        var deadline = DateTime.UtcNow.AddSeconds(3);
        while (!OpenClipboard(IntPtr.Zero)) {
            if (DateTime.UtcNow >= deadline) throw new InvalidOperationException("Clipboard unavailable for restoration");
            System.Threading.Thread.Sleep(20);
        }
        try { if (!EmptyClipboard()) throw new InvalidOperationException("Could not restore empty clipboard"); }
        finally { CloseClipboard(); }
    }
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll")] static extern bool GetGUIThreadInfo(uint thread, ref GuiInfo info);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessageW(IntPtr window, uint message, IntPtr wparam, IntPtr lparam);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr SendMessageW(IntPtr window, uint message, int wparam, StringBuilder text);
    public static void SetText(IntPtr window, string text) { SendMessageW(window, 0x000C, 0, new StringBuilder(text)); }

    // Key presses go through the real input queue and the dialog manager.
    public static void KeyStroke(ushort key, ushort modifier) {
        if (!Environment.Is64BitProcess) throw new InvalidOperationException("Harness expects x64");
        var inputs = new System.Collections.Generic.List<Input>();
        if (modifier != 0) inputs.Add(Key(modifier, false));
        inputs.Add(Key(key, false)); inputs.Add(Key(key, true));
        if (modifier != 0) inputs.Add(Key(modifier, true));
        if (SendInput((uint)inputs.Count, inputs.ToArray(), Marshal.SizeOf(typeof(Input))) != inputs.Count) {
            // Release both keys if input injection fails partially.
            SendInput(2, new [] {Key(key, true), Key(modifier, true)}, Marshal.SizeOf(typeof(Input)));
            throw new InvalidOperationException("Windows keyboard input injection failed");
        }
    }
    private static Input Key(ushort key, bool up) {
        return new Input {Type = 1, Keyboard = new Keyboard {Key = key, Flags = up ? 2u : 0u}};
    }
    // The focused control of a window's thread, readable from another process.
    public static IntPtr Focus(IntPtr window) {
        uint process; uint thread = GetWindowThreadProcessId(window, out process);
        var info = new GuiInfo(); info.Size = Marshal.SizeOf(info);
        return GetGUIThreadInfo(thread, ref info) ? info.Focus : IntPtr.Zero;
    }
    // Alert events (EVENT_SYSTEM_ALERT) are what the app raises so a reader speaks a status
    // change; this records which window each one came from. Needs a pumping thread.
    public delegate void WinEventProc(IntPtr hook, uint eventType, IntPtr window, int objectId, int childId, uint thread, uint time);
    [DllImport("user32.dll")] static extern IntPtr SetWinEventHook(uint min, uint max, IntPtr module, WinEventProc callback, uint process, uint thread, uint flags);
    static WinEventProc alertCallback;
    static readonly IntPtr[] alerts = new IntPtr[4096];
    static int alertCount;
    public static void WatchAlerts(uint process) {
        alertCallback = (hook, eventType, window, objectId, childId, thread, time) => { lock (alerts) { if (alertCount < alerts.Length) alerts[alertCount++] = window; } };
        if (SetWinEventHook(0x0002, 0x0002, IntPtr.Zero, alertCallback, process, 0, 0) == IntPtr.Zero) throw new InvalidOperationException("Could not watch accessibility alerts");
    }
    public static int AlertsFrom(IntPtr window) { lock (alerts) { int n = 0; for (int i = 0; i < alertCount; i++) if (alerts[i] == window) n++; return n; } }
    // The classic control's default IAccessible: what Narrator and other readers query.
    // Read through IDispatch so no extra assembly reference is needed.
    [DllImport("oleacc.dll")] static extern int AccessibleObjectFromWindow(IntPtr window, uint objectId, ref Guid iid, [MarshalAs(UnmanagedType.IDispatch)] out object accessible);
    static object AccessibleOf(IntPtr window) {
        var iid = new Guid("618736E0-3C3D-11CF-810C-00AA00389B71");
        object accessible;
        Marshal.ThrowExceptionForHR(AccessibleObjectFromWindow(window, 0xfffffffc, ref iid, out accessible));
        return accessible;
    }
    static object AccessibleProperty(IntPtr window, string name) {
        var accessible = AccessibleOf(window);
        return accessible.GetType().InvokeMember(name, System.Reflection.BindingFlags.GetProperty, null, accessible, new object[] { 0 });
    }
    public static string AccessibleName(IntPtr window) { return (string)AccessibleProperty(window, "accName"); }
    public static int AccessibleState(IntPtr window) { return Convert.ToInt32(AccessibleProperty(window, "accState")); }
    public static string Text(IntPtr control) {
        var text = new StringBuilder(8192); SendMessageW(control, 0x000D, 8192, text); // WM_GETTEXT
        return text.ToString().Replace("\r\n", "\n");
    }
}
'@
[SettingsNative]::SetThreadDpiAwarenessContext([IntPtr](-4)) | Out-Null
New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null

# --- control lookup: pages are children of the dialog, controls children of pages ---
$PAGE = @{ Date = 111; Appearance = 112; Startup = 113; Support = 114; Templates = 115; Interaction = 116 }
function Control([IntPtr]$Window, [int]$Page, [int]$Id) {
    if ($Page -eq 0) { return [SettingsNative]::GetDlgItem($Window, $Id) }
    return [SettingsNative]::GetDlgItem([SettingsNative]::GetDlgItem($Window, $Page), $Id)
}
function Press([int]$Key, [int]$Modifier = 0) { [SettingsNative]::KeyStroke([uint16]$Key, [uint16]$Modifier); Start-Sleep -Milliseconds 150 }
function Type-Text([string]$Text) {
    foreach ($c in $Text.ToCharArray()) {
        if ($c -eq '%') { [SettingsNative]::KeyStroke(0x35, 0x10) }
        elseif ($c -eq '.') { [SettingsNative]::KeyStroke(0xBE, 0) }
        elseif ([char]::IsUpper($c)) { [SettingsNative]::KeyStroke([uint16][char]$c, 0x10) }
        elseif ([char]::IsLower($c)) { [SettingsNative]::KeyStroke([uint16][char]::ToUpper($c), 0) }
        elseif ([char]::IsDigit($c)) { [SettingsNative]::KeyStroke([uint16][char]$c, 0) }
        else { throw "Type-Text does not support '$c'" }
        Start-Sleep -Milliseconds 40
    }
    Start-Sleep -Milliseconds 300
}
function Click([IntPtr]$Button) { [SettingsNative]::SendMessageW($Button, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null; Start-Sleep -Milliseconds 500 } # BM_CLICK
function Focused-Id([IntPtr]$Window) { [SettingsNative]::GetDlgCtrlID([SettingsNative]::Focus($Window)) }
function Assert([bool]$Condition, [string]$Message) { if (-not $Condition) { throw $Message } }
. (Join-Path $PSScriptRoot 'confirm-prompt.ps1')
Add-Type -AssemblyName System.Windows.Forms
# Let queued out-of-process accessibility events reach this thread's callbacks.
function Pump([int]$Milliseconds) {
    $end = [DateTime]::UtcNow.AddMilliseconds($Milliseconds)
    while ([DateTime]::UtcNow -lt $end) { [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 20 }
}
function Capture-Window([IntPtr]$Window, [string]$Name) {
    $rect = New-Object SettingsNative+Rect
    if (![SettingsNative]::GetWindowRect($Window, [ref]$rect)) { throw 'Could not measure Settings window' }
    $bitmap = [Drawing.Bitmap]::new(($rect.Right - $rect.Left), ($rect.Bottom - $rect.Top))
    try {
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        try {
            $dc = $graphics.GetHdc()
            try { if (![SettingsNative]::PrintWindow($Window, $dc, 2)) { throw 'Native dialog capture failed' } }
            finally { $graphics.ReleaseHdc($dc) }
        } finally { $graphics.Dispose() }
        $bitmap.Save((Join-Path (Resolve-Path $OutputDirectory) $Name), [Drawing.Imaging.ImageFormat]::Png)
    } finally { $bitmap.Dispose() }
}

# --- the current user's preferences are saved and restored around the run ---
$preferences = Join-Path $env:LOCALAPPDATA 'ElevenClock-rs\preferences.dat'
$backup = $null
if (Test-Path $preferences) { $backup = [IO.File]::ReadAllBytes($preferences) }
$templatesFile = Join-Path $env:LOCALAPPDATA 'ElevenClock-rs\templates.json'
$templatesBackup = if (Test-Path -LiteralPath $templatesFile) { [IO.File]::ReadAllBytes($templatesFile) } else { $null }

# Processes of this executable that exist before the run (other tests, helpers).
$baseline = @(Get-Process -Name elevenclock-rs -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
# --- Startup: the real per-user startup registration is saved, cleared and restored ---
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$approvedKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run'
$startupName = 'ElevenClockRust'
$neighbour = 'ElevenClockRustHarnessNeighbour'
function Get-Registered { (Get-ItemProperty -Path $runKey -Name $startupName -ErrorAction SilentlyContinue).$startupName }
function Get-Approved { (Get-ItemProperty -Path $approvedKey -Name $startupName -ErrorAction SilentlyContinue).$startupName }
function Clear-Startup {
    Remove-ItemProperty -Path $runKey -Name $startupName -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $approvedKey -Name $startupName -ErrorAction SilentlyContinue
}
$startupBackup = @{ Run = Get-Registered; Approved = Get-Approved }
$app = $null
$isolated = $null
$startupTouched = $false
try {
    if (Test-Path -LiteralPath $preferences) { Remove-Item -LiteralPath $preferences -Force }
    if (Test-Path -LiteralPath $templatesFile) { Remove-Item -LiteralPath $templatesFile }
    $startupTouched = $true
    Clear-Startup
    # A launcher beside the executable makes it a managed copy (ADR 0004), which registers
    # the launcher for startup. This harness covers the plain app, so a build folder that
    # also holds the launcher is tested through a lone copy of the executable.
    $sibling = Join-Path (Split-Path (Resolve-Path -LiteralPath $Executable).Path) 'elevenclock-rs-launcher.exe'
    if (Test-Path -LiteralPath $sibling) {
        $isolated = Join-Path ([IO.Path]::GetTempPath()) "settings-smoke-$([guid]::NewGuid().ToString('N'))"
        New-Item -ItemType Directory -Path $isolated | Out-Null
        $Executable = Copy-Item -LiteralPath $Executable -Destination $isolated -PassThru | Select-Object -ExpandProperty FullName
    }
    $app = Start-Process $Executable -PassThru
    function Wait-Settings([bool]$Open, [string]$What) {
        $deadline = [DateTime]::UtcNow.AddSeconds(15)
        do {
            Start-Sleep -Milliseconds 100
            $app.Refresh()
            if ($app.HasExited) { throw "Application exited while waiting for: $What" }
            $isOpen = [SettingsNative]::Settings($app.Id) -ne [IntPtr]::Zero
        } while ($isOpen -ne $Open -and [DateTime]::UtcNow -lt $deadline)
        if ($isOpen -ne $Open) { throw "Timed out waiting for: $What" }
    }
    function Foreground([IntPtr]$Window) {
        [SettingsNative]::SetForegroundWindow($Window) | Out-Null
        $deadline = [DateTime]::UtcNow.AddSeconds(3)
        while ([SettingsNative]::GetForegroundWindow() -ne $Window -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
        Assert ([SettingsNative]::GetForegroundWindow() -eq $Window) 'Keyboard test cannot activate the actual dialog'
    }
    $steps = [ordered]@{}
    Wait-Settings $true 'first launch to open Settings'
    $window = [SettingsNative]::Settings($app.Id)
    $dpi = [SettingsNative]::GetDpiForWindow($window)
    if ($ExpectedDpi -ne 0 -and $dpi -ne $ExpectedDpi) { throw "Actual window DPI $dpi differs from requested $ExpectedDpi" }
    Start-Sleep -Milliseconds 500

    # 1. First run: welcome text, and nothing is written until the user acts.
    Assert ([SettingsNative]::Text((Control $window 0 1101)) -like 'Welcome to ElevenClock-rs*') 'First launch must show the welcome text'
    $steps.firstRun = 'Welcome text shown on the first launch'

    # 2. Structure: every page and control the contract names exists.
    foreach ($id in 1100, 1102, 1107, 1108, 1109, 1110, 1003, 1104, 1105, 1, 2) { Assert ((Control $window 0 $id) -ne [IntPtr]::Zero) "Missing main control $id" }
    foreach ($id in 1201, 1202, 1203, 1204, 1205) { Assert ((Control $window $PAGE.Date $id) -ne [IntPtr]::Zero) "Missing Date and time control $id" }
    foreach ($id in 1301, 1302, 1303, 1304, 1305, 1306, 1319) { Assert ((Control $window $PAGE.Appearance $id) -ne [IntPtr]::Zero) "Missing Appearance control $id" }
    foreach ($id in 1312, 1313, 1314, 1315, 1317) { Assert ((Control $window $PAGE.Interaction $id) -ne [IntPtr]::Zero) "Missing Interaction control $id" }
    Assert ((Control $window $PAGE.Startup 1401) -ne [IntPtr]::Zero) 'Missing Startup page'
    Assert ((Control $window $PAGE.Support 1501) -ne [IntPtr]::Zero) 'Missing Support page'
    foreach ($id in 1601..1610) { Assert ((Control $window $PAGE.Templates $id) -ne [IntPtr]::Zero) "Missing Templates control $id" }
    Assert ([SettingsNative]::Text((Control $window $PAGE.Support 1501)) -like '*version*') 'Support page must show the version'
    Assert (-not [SettingsNative]::IsWindowEnabled((Control $window 0 1105))) 'Apply must be disabled while nothing changed'
    $fileVersion = $app.MainModule.FileVersionInfo.ProductVersion
    Assert ([SettingsNative]::Text((Control $window 0 1107)) -eq "ElevenClock-rs $fileVersion") 'Settings version must match the executable product version'
    $updates = Control $window 0 1108
    Assert ([SettingsNative]::AccessibleName($updates) -eq 'GitHub Releases') 'Update button must have an accessible name'
    Assert (([SettingsNative]::AccessibleState($updates) -band 0x100000) -ne 0) 'Update button must be keyboard focusable'
    Assert ([SettingsNative]::AccessibleName((Control $window 0 1109)) -eq 'Check now') 'Check now must have an accessible name'
    Assert ([SettingsNative]::AccessibleName((Control $window 0 1110)) -eq 'Check for updates automatically') 'Automatic checkbox must have an accessible name'
    Assert ([SettingsNative]::SendMessageW((Control $window 0 1110), 0x00F0, [IntPtr]::Zero, [IntPtr]::Zero) -eq [IntPtr]::Zero) 'Automatic checks must default to off'
    $steps.structure = 'All pages and controls present; Apply disabled when clean'

    # 3. Tab order and mnemonics, through the real input queue.
    Foreground $window
    $expected = 1100, 1201, 1202, 1204, 1205, 1108, 1109, 1110, 1003, 1104, 1, 2
    $actual = @(Focused-Id $window)
    1..($expected.Count - 1) | ForEach-Object { Press 9; $actual += Focused-Id $window }
    Assert (($actual -join ',') -eq ($expected -join ',')) "Tab order was $($actual -join ',') but expected $($expected -join ',')"
    Press 9; Assert ((Focused-Id $window) -eq 1100) 'Tab cycle must wrap to the page tabs'
    Press 9 0x10; Assert ((Focused-Id $window) -eq 2) 'Shift+Tab must go back'
    Press 70 18; Assert ((Focused-Id $window) -eq 1202) 'Alt+F must focus the format editor'
    Press 77 18; Assert ((Focused-Id $window) -eq 1110) 'Alt+M must focus the automatic update checkbox'
    Press 77 18
    Assert ([SettingsNative]::SendMessageW((Control $window 0 1110), 0x00F0, [IntPtr]::Zero, [IntPtr]::Zero) -eq [IntPtr]::Zero) 'Toggling automatic checks twice must restore off without applying'
    $steps.keyboard = "Tab order $($expected -join ' > '), wrap, Shift+Tab and Alt+F passed"

    # 4. Live preview: the documented fixture and the ISO year boundary.
    $preview = [SettingsNative]::Text((Control $window $PAGE.Date 1204))
    Assert ($preview -match 'Tue 13 Oct 2026 \(ISO week-year 2026, week 42\): 12:34 . 2642\.2') "Fixture preview missing: $preview"
    Assert ($preview -match 'Fri 1 Jan 2027 \(ISO week-year 2026, week 53\): 12:34 . 2653\.5') "ISO year boundary preview missing: $preview"
    # The automatic-update mnemonic checks leave focus on their checkbox.
    Press 70 18; Assert ((Focused-Id $window) -eq 1202) 'Alt+F must return focus to the format editor before typing'
    Press 65 0x11                  # Ctrl+A in the format editor
    Type-Text '%y%V.%u'            # calendar-year preset, typed
    $preview = [SettingsNative]::Text((Control $window $PAGE.Date 1204))
    Assert ($preview -match 'Tue 13 Oct 2026 .*: 2642\.2') "Fixture must still preview 2642.2: $preview"
    Assert ($preview -match 'Fri 1 Jan 2027 .*: 2753\.5') "Calendar-year preset must preview 2753.5 on 1 Jan 2027: $preview"
    $selected = [SettingsNative]::SendMessageW((Control $window $PAGE.Date 1201), 0x147, [IntPtr]::Zero, [IntPtr]::Zero).ToInt32() # CB_GETCURSEL
    Assert ($selected -eq 1) "Typing a preset's format must select that preset, not index $selected"
    Assert ([SettingsNative]::IsWindowEnabled((Control $window 0 1105))) 'Apply must enable after an edit'
    $steps.preview = 'Fixture previews 2642.2; ISO week-year 2653.5 vs calendar year 2753.5 on 2027-01-01'

    # 5. An invalid token is explained beside the editor and is not applied.
    Press 65 0x11; Type-Text '%Q'
    $problem = [SettingsNative]::Text((Control $window $PAGE.Date 1203))
    Assert ($problem -like '*not a supported token*') "Format error not shown beside the editor: '$problem'"
    Click (Control $window 0 1105)
    Assert ([SettingsNative]::Text((Control $window 0 1102)) -like '*not applied*') 'Applying an invalid format must say it was not applied'
    Assert (-not (Test-Path $preferences)) 'An invalid format must not write preferences'
    $steps.invalidFormat = 'Error shown beside the editor; Apply refused and nothing was written'

    # 6. A valid edit is applied and persisted.
    Press 65 0x11; Type-Text '%y%V.%u'
    Click (Control $window 0 1105)
    Assert ([SettingsNative]::Text((Control $window 0 1102)) -like 'Settings applied*') 'Apply did not report success'
    Assert ((Test-Path $preferences) -and ((Get-Content $preferences -Raw) -like '*%y%V.%u*')) 'Applied format was not persisted'
    Assert (-not [SettingsNative]::IsWindowEnabled((Control $window 0 1105))) 'Apply must disable again once applied'
    $steps.apply = 'Apply reported success and persisted the format without a restart'

    # 7. Font bounds are reported beside the control.
    Press 0x22 0x11                # Ctrl+PageDown: Appearance
    Press 9; Press 9               # radio group, then the font size
    Assert ((Focused-Id $window) -eq 1303) 'Font size must be reachable by Tab'
    Type-Text '30'
    Assert ([SettingsNative]::Text((Control $window $PAGE.Appearance 1305)) -like '*between 6 and 24*') 'Font bound error not shown beside the control'
    $steps.fontBounds = 'Out-of-range size explained beside the control'

    # 8. Cancel discards; closing keeps the clock running; a second launch shows
    #    Settings again with the saved values, never the discarded ones.
    Click (Control $window 0 2)
    Wait-Settings $false 'Cancel to close Settings'
    $app.Refresh(); Assert (-not $app.HasExited) 'Cancel must leave the clock running'
    $again = Start-Process $Executable -PassThru
    if (!$again.WaitForExit(15000)) { $again.Kill(); throw 'Second launch did not exit' }
    Assert ($again.ExitCode -eq 0) "Second launch exit code $($again.ExitCode)"
    Wait-Settings $true 'second launch to show Settings in the existing process'
    $window = [SettingsNative]::Settings($app.Id)
    Start-Sleep -Milliseconds 500
    Assert ([SettingsNative]::Text((Control $window $PAGE.Appearance 1303)) -eq '9') 'Cancelled font size must not return'
    Assert ([SettingsNative]::Text((Control $window $PAGE.Date 1202)) -eq '%y%V.%u') 'Saved format must be shown after reopening'
    Assert ([SettingsNative]::Text((Control $window 0 1101)) -like 'ElevenClock-rs keeps running*') 'Welcome text must only show once'
    Assert ([SettingsNative]::GetForegroundWindow() -eq $window) 'The second launch must bring Settings to the front'
    $steps.cancel = 'Cancel discarded the draft, the clock kept running and a second launch refocused Settings'

    # 8-consent. Automatic update checks are opt-in: enabling one is applied, persisted
    #     and shown again after reopening; it is switched back off so the run makes no
    #     further update traffic.
    $auto = Control $window 0 1110
    Assert ([SettingsNative]::SendMessageW($auto, 0x00F0, [IntPtr]::Zero, [IntPtr]::Zero) -eq [IntPtr]::Zero) 'Automatic checks must still be off after Cancel'
    Click $auto
    Assert ([SettingsNative]::SendMessageW($auto, 0x00F0, [IntPtr]::Zero, [IntPtr]::Zero).ToInt32() -eq 1) 'Clicking the automatic checkbox must check it'
    Click (Control $window 0 1105)
    Assert ((Get-Content $preferences -Raw) -match '"update_check_enabled"\s*:\s*true') 'Enabled consent was not persisted'
    Click (Control $window 0 2)
    Wait-Settings $false 'Cancel to close Settings after enabling checks'
    $again = Start-Process $Executable -PassThru
    if (!$again.WaitForExit(15000)) { $again.Kill(); throw 'Relaunch after enabling checks did not exit' }
    Wait-Settings $true 'relaunch to show Settings after enabling checks'
    $window = [SettingsNative]::Settings($app.Id)
    Start-Sleep -Milliseconds 500
    $auto = Control $window 0 1110
    Assert ([SettingsNative]::SendMessageW($auto, 0x00F0, [IntPtr]::Zero, [IntPtr]::Zero).ToInt32() -eq 1) 'Enabled consent must be checked after reopening Settings'
    Click $auto
    Click (Control $window 0 1105)
    Assert ((Get-Content $preferences -Raw) -match '"update_check_enabled"\s*:\s*false') 'Disabled consent was not persisted'
    $steps.consent = 'Automatic-check consent persisted when enabled, survived a reopen and was switched back off'

    # 8a. Startup: the checkbox is the real HKCU Run registration, read back from
    #     Windows after every action. Off by default; only the dedicated value changes.
    Foreground $window
    $exe = $app.MainModule.FileName
    $expectedCommand = '"' + $exe + '" --startup'
    $check = Control $window $PAGE.Startup 1402
    $repair = Control $window $PAGE.Startup 1404
    $feedback = Control $window $PAGE.Startup 1405
    function Startup-Checked { [SettingsNative]::SendMessageW($check, 0x00F0, [IntPtr]::Zero, [IntPtr]::Zero).ToInt32() } # BM_GETCHECK
    function Startup-Text { [SettingsNative]::Text((Control $window $PAGE.Startup 1401)) }
    function Show-Startup-Page {  # leave and re-enter the page: it is read from Windows each time
        Press 0x22 0x11; Press 0x21 0x11           # Support, then back to Startup
    }
    Press 0x22 0x11; Press 0x22 0x11           # Ctrl+PageDown twice: Startup
    Assert ($null -eq (Get-Registered)) 'Startup must default to off: nothing registered'
    Assert ((Startup-Checked) -eq 0) 'The startup checkbox must start unchecked'
    Assert ((Startup-Text) -like 'ElevenClock-rs does not start when you sign in*') "Off status was: $(Startup-Text)"
    Assert (-not [SettingsNative]::IsWindowEnabled($repair)) 'Repair must be disabled when nothing is stale'
    Assert ([SettingsNative]::IsWindowEnabled($check)) 'The startup checkbox must be usable'
    # Keyboard: Tab reaches the checkbox and the status text; Space toggles the checkbox.
    Press 9; Assert ((Focused-Id $window) -eq 1402) 'Tab from the page tabs must reach the startup checkbox'
    Press 9; Assert ((Focused-Id $window) -eq 1401) 'Tab must then reach the startup status'
    Press 9 0x10; Assert ((Focused-Id $window) -eq 1402) 'Shift+Tab must return to the startup checkbox'
    # A fresh account may have no login-startup values, so Windows need not have
    # created the Run key yet. The harness writes its neighbour before the app does.
    if (-not (Test-Path $runKey)) { New-Item -Path $runKey -Force | Out-Null }
    Set-ItemProperty -Path $runKey -Name $neighbour -Value '"C:\Neighbour\app.exe" /quiet'
    Press 0x20                                  # Space on the focused checkbox
    Start-Sleep -Milliseconds 500
    Assert ((Get-Registered) -eq $expectedCommand) "Enabling must register exactly the quoted executable and marker; found: $(Get-Registered)"
    Assert ((Startup-Checked) -eq 1) 'The checkbox must show the registration'
    Assert ((Startup-Text) -like 'ElevenClock-rs starts when you sign in*') "On status was: $(Startup-Text)"
    Assert ([SettingsNative]::Text($feedback) -like '*will start when you sign in*') "Enable feedback was: $([SettingsNative]::Text($feedback))"
    Assert ((Get-ItemProperty -Path $runKey -Name $neighbour).$neighbour -eq '"C:\Neighbour\app.exe" /quiet') 'Enabling must leave other Run values untouched'
    Assert ([SettingsNative]::GetForegroundWindow() -eq $window) 'Changing startup must not move the window'
    # What Windows would run at logon: the registered command, while the app already runs.
    $registered = Get-Registered
    $before = @(Get-Process -Name elevenclock-rs -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    $logon = Start-Process -FilePath $exe -ArgumentList '--startup' -PassThru
    if (!$logon.WaitForExit(15000)) { $logon.Kill(); throw 'The logon-style launch did not exit while the app was running' }
    Assert ($logon.ExitCode -eq 0) "Logon-style launch exit code $($logon.ExitCode)"
    $after = @(Get-Process -Name elevenclock-rs -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    Assert (($after.Count -eq $before.Count) -and ($after -contains $app.Id)) 'A logon-style launch must not leave a second instance'
    Assert ((@(Get-Process -Name elevenclock-rs | Where-Object { [SettingsNative]::Settings($_.Id) -ne [IntPtr]::Zero })).Count -eq 1) 'A logon-style launch must not open another Settings window'
    # Disable: only the dedicated value goes away; the neighbour stays.
    Press 0x20; Start-Sleep -Milliseconds 500
    Assert ($null -eq (Get-Registered)) 'Disabling must remove the registration'
    Assert ((Startup-Checked) -eq 0) 'The checkbox must show it is off'
    Assert ((Get-ItemProperty -Path $runKey -Name $neighbour).$neighbour -eq '"C:\Neighbour\app.exe" /quiet') 'Disabling must leave other Run values untouched'
    Assert ([SettingsNative]::Text($feedback) -like '*no longer start*') "Disable feedback was: $([SettingsNative]::Text($feedback))"
    $steps.startupToggle = 'Startup defaults off; Space enables exactly the quoted executable + --startup, a logon-style launch leaves one instance, disabling removes only that value'
    # A moved portable copy: reported, never silently rewritten, repaired only on request.
    Set-ItemProperty -Path $runKey -Name $startupName -Value '"C:\Gone Away\Eleven Clock\elevenclock-rs.exe" --startup'
    Show-Startup-Page
    Assert ([SettingsNative]::IsWindowEnabled($repair)) 'Repair must be offered for a stale entry'
    Assert ((Startup-Text) -like '*no longer exists*C:\Gone Away\Eleven Clock\elevenclock-rs.exe*') "Stale status was: $(Startup-Text)"
    Assert ((Get-Registered) -like '*Gone Away*') 'Showing the page must not repair the entry'
    Click $repair
    Assert ((Get-Registered) -eq $expectedCommand) 'Repair must point the entry at this executable'
    Assert (-not [SettingsNative]::IsWindowEnabled($repair)) 'Repair must disable itself once it worked'
    Assert ((Focused-Id $window) -eq 1402) 'Keyboard focus must stay on the page after Repair'
    Assert ((Startup-Text) -like 'ElevenClock-rs starts when you sign in*') "Repaired status was: $(Startup-Text)"
    # Windows' own startup list can switch the entry off; the page says so and can undo it.
    if (-not (Test-Path $approvedKey)) { New-Item -Path $approvedKey -Force | Out-Null }  # absent on a clean account
    Set-ItemProperty -Path $approvedKey -Name $startupName -Type Binary -Value ([byte[]](3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0))
    Show-Startup-Page
    Assert ((Startup-Checked) -eq 0) 'An entry Windows switched off must not show as on'
    Assert ((Startup-Text) -like '*Windows has it turned off*') "Disabled-in-Windows status was: $(Startup-Text)"
    Click $check
    Assert ((Startup-Checked) -eq 1) 'Selecting the checkbox must turn the entry back on'
    Assert ($null -eq (Get-Approved)) 'Turning it back on must clear the Windows flag of this value'
    Assert ((Get-Registered) -eq $expectedCommand) 'The registration must still be the exact command'
    Capture-Window $window 'startup.png'
    Click $check
    Assert ($null -eq (Get-Registered)) 'Startup must end the check switched off'
    Remove-ItemProperty -Path $runKey -Name $neighbour -ErrorAction SilentlyContinue
    Press 0x21 0x11; Press 0x21 0x11           # back to Date and time
    $steps.startupRepair = 'A stale entry is reported and repaired only on request; an entry switched off in Windows is shown as off and turned back on by the checkbox'

    # 8b. Support: status, a bounded Refresh status, the previewed report, Copy
    #     diagnostics to the real clipboard, redaction and the bounded local log.
    Foreground $window
    1..3 | ForEach-Object { Press 0x22 0x11 }   # Ctrl+PageDown: Appearance, Startup, Support
    $status = [SettingsNative]::Text((Control $window $PAGE.Support 1501))
    Assert ($status -like 'ElevenClock-rs version *') "Support status must lead with the version: $status"
    Assert ($status -match 'Windows 10\.0\.\d+') "Support status must show the Windows build: $status"
    Assert ($status -match 'Status: ') "Support status must say where replacement stands: $status"
    $report = [SettingsNative]::Text((Control $window $PAGE.Support 1503))
    Assert ($report -like 'ElevenClock-rs diagnostics*') "Report preview missing: $report"
    foreach ($field in 'App version:', 'App commit:', 'Windows:', 'Architecture:', 'Clock replacement:', 'Taskbar discovery:', 'Taskbars:') {
        Assert ($report.Contains($field)) "Report is missing '$field'"
    }
    foreach ($private in @($env:USERNAME, $env:USERPROFILE, 'C:\Users')) {
        Assert (-not $report.ToLowerInvariant().Contains($private.ToLowerInvariant())) "Report leaks '$private'"
    }
    # Layout at the current scale: every Support control lies inside its page and no two
    # overlap, so nothing is clipped or covered at any DPI (checked at 100-200% in CI).
    $pageRect = New-Object SettingsNative+Rect
    [SettingsNative]::GetWindowRect((Control $window 0 $PAGE.Support), [ref]$pageRect) | Out-Null
    $rects = @{}
    foreach ($id in 1501, 1502, 1503, 1504, 1505, 1506) {
        $r = New-Object SettingsNative+Rect
        [SettingsNative]::GetWindowRect((Control $window $PAGE.Support $id), [ref]$r) | Out-Null
        Assert (($r.Left -ge $pageRect.Left) -and ($r.Top -ge $pageRect.Top) -and ($r.Right -le $pageRect.Right) -and ($r.Bottom -le $pageRect.Bottom)) "Support control $id lies outside its page"
        $rects[$id] = $r
    }
    foreach ($a in $rects.Keys) { foreach ($b in $rects.Keys) {
        if ($a -lt $b) {
            $x = $rects[$a]; $y = $rects[$b]
            $overlap = ($x.Left -lt $y.Right) -and ($y.Left -lt $x.Right) -and ($x.Top -lt $y.Bottom) -and ($y.Top -lt $x.Bottom)
            Assert (-not $overlap) "Support controls $a and $b overlap"
        }
    } }
    # What a screen reader is given: a name, a role and keyboard focusability. Edits are
    # named by the label before them; this is the data Narrator speaks, not its speech.
    $names = [ordered]@{}
    foreach ($entry in @(@(1501, 'status', 'Status*'), @(1502, 'refresh', 'Refresh status'), @(1503, 'report', 'Report text*'), @(1504, 'copy', 'Copy diagnostics'), @(1506, 'fileIssue', 'Report a problem'))) {
        $handle = Control $window $PAGE.Support $entry[0]
        $names[$entry[1]] = [SettingsNative]::AccessibleName($handle)
        Assert ($names[$entry[1]] -like $entry[2]) "Support $($entry[1]) accessible name was '$($names[$entry[1]])', expected '$($entry[2])'"
        Assert (([SettingsNative]::AccessibleState($handle) -band 0x100000) -ne 0) "Support $($entry[1]) is not keyboard focusable"
    }
    $steps.supportAccessibleNames = ($names.GetEnumerator() | ForEach-Object { "$($_.Key)='$($_.Value)'" }) -join '; '
    # Refresh status answers within the bound and never leaves the dialog busy.
    $feedback = Control $window $PAGE.Support 1505
    # Keyboard only: Tab walks status, Refresh, report, Copy and Report a problem; Alt+F presses Refresh.
    $supportOrder = 1501, 1502, 1503, 1504, 1506
    $actual = @()
    1..$supportOrder.Count | ForEach-Object { Press 9; $actual += Focused-Id $window }
    Assert (($actual -join ',') -eq ($supportOrder -join ',')) "Support tab order was $($actual -join ',') but expected $($supportOrder -join ',')"
    [SettingsNative]::WatchAlerts([uint32]$app.Id)
    $alertsBefore = [SettingsNative]::AlertsFrom($feedback)
    Press 70 18
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while (([SettingsNative]::Text($feedback) -ne 'Status refreshed.') -and [DateTime]::UtcNow -lt $deadline) { Pump 200 }
    Assert ([SettingsNative]::Text($feedback) -eq 'Status refreshed.') "Refresh status did not finish: '$([SettingsNative]::Text($feedback))'"
    Pump 300
    # One alert when the check starts and one when it ends, both from the result line.
    Assert (([SettingsNative]::AlertsFrom($feedback) - $alertsBefore) -ge 2) 'Refresh status must announce that it started and finished'
    # Copy diagnostics writes exactly the previewed text, only because it was clicked.
    $clipboardBefore = Get-Clipboard -Raw
    $sentinel = "Support sentinel $([Guid]::NewGuid())"
    Set-Clipboard -Value $sentinel
    Start-Sleep -Milliseconds 300
    Assert ((Get-Clipboard -Raw).Trim() -eq $sentinel) 'Opening and refreshing Support must not touch the clipboard'
    # Contention: a separate process holds the clipboard open. Copy must fail quickly
    # with an accessible message, leave the old contents alone and keep the window alive.
    $flag = Join-Path $env:TEMP "r11-clipboard-held-$([Guid]::NewGuid()).flag"
    $holderScript = Join-Path $env:TEMP "r11-clipboard-holder-$([Guid]::NewGuid()).ps1"
    Set-Content -Path $holderScript -Encoding UTF8 -Value @'
param([string]$Flag)
Add-Type -MemberDefinition '[DllImport("user32.dll")] public static extern bool OpenClipboard(IntPtr owner); [DllImport("user32.dll")] public static extern bool CloseClipboard();' -Name Clip -Namespace Holder
# Another process (a clipboard viewer, or the Set/Get-Clipboard just above) may still
# have it open for a moment; OpenClipboard fails rather than waits, so retry briefly.
$deadline = [DateTime]::UtcNow.AddSeconds(5)
while (-not [Holder.Clip]::OpenClipboard([IntPtr]::Zero)) {
    if ([DateTime]::UtcNow -ge $deadline) { exit 2 }
    Start-Sleep -Milliseconds 50
}
try {
    Set-Content -Path $Flag -Value 'held'
    # Keep ownership until the parent finishes its assertions, with a bounded fallback
    # if the parent exits unexpectedly.
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while ((Test-Path $Flag) -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 50 }
} finally {
    [Holder.Clip]::CloseClipboard() | Out-Null
}
'@
    $holder = Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $holderScript, $flag -PassThru -WindowStyle Hidden
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds(15)
        while (-not (Test-Path $flag) -and -not $holder.HasExited -and [DateTime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 100 }
        $holderExit = if ($holder.HasExited) { "exit code $($holder.ExitCode)" } else { 'still running' }
        Assert (Test-Path $flag) "The clipboard holder did not take the clipboard ($holderExit)"
        # Starting the holder can deactivate Settings. BM_CLICK can be ignored for
        # an inactive dialog, so restore activation before testing the copy action.
        Foreground $window
        Assert (-not $holder.HasExited) 'The clipboard holder exited before Copy'
        $held = [Diagnostics.Stopwatch]::StartNew()
        Click (Control $window $PAGE.Support 1504)   # includes a 500 ms settle
        $busy = [SettingsNative]::Text($feedback)
        Assert ($busy -like 'Diagnostics were not copied. Another program is using the clipboard*') "A held clipboard must be reported: '$busy'"
        Assert ($busy -like '*Your clipboard was not changed.') "A held clipboard must not be cleared: '$busy'"
        Assert ($held.Elapsed.TotalSeconds -lt 3) 'Copy blocked the window while the clipboard was held'
        Assert ([SettingsNative]::IsWindowEnabled((Control $window $PAGE.Support 1504))) 'The window must stay usable while the clipboard is held'
        Remove-Item $flag -Force
        Assert ($holder.WaitForExit(15000)) 'The clipboard holder did not release the clipboard'
        Assert ((Get-Clipboard -Raw).Trim() -eq $sentinel) 'The old clipboard contents must survive a failed copy'
    } finally {
        if (-not $holder.HasExited) { $holder.Kill() }
        $holder.Dispose()
        Remove-Item $flag, $holderScript -Force -ErrorAction SilentlyContinue
    }
    # Runtime discovery may update the report and clear the old Copy feedback.
    # Observe the action promptly instead of Click's fixed 500 ms settle + Pump 300.
    # Retry only if the report actually changed; a stable failed copy still fails.
    $copyDeadline = [DateTime]::UtcNow.AddSeconds(5)
    do {
        $report = [SettingsNative]::Text((Control $window $PAGE.Support 1503))
        $alertsBefore = [SettingsNative]::AlertsFrom($feedback)
        [SettingsNative]::SendMessageW((Control $window $PAGE.Support 1504), 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null # BM_CLICK
        $actionDeadline = [DateTime]::UtcNow.AddSeconds(1)
        do {
            Pump 20
            $copyFeedback = [SettingsNative]::Text($feedback)
            $reportChanged = [SettingsNative]::Text((Control $window $PAGE.Support 1503)) -ne $report
        } while (-not $reportChanged -and ($copyFeedback -ne 'Diagnostics copied to the clipboard.' -or [SettingsNative]::AlertsFrom($feedback) -le $alertsBefore) -and [DateTime]::UtcNow -lt $actionDeadline)
        $copied = (Get-Clipboard -Raw).Replace("`r`n", "`n")
        $reportChanged = $reportChanged -or ([SettingsNative]::Text((Control $window $PAGE.Support 1503)) -ne $report)
    } while ($reportChanged -and [DateTime]::UtcNow -lt $copyDeadline)
    Assert (-not $reportChanged) 'The diagnostics report did not stabilize during the bounded Copy check'
    Assert (([SettingsNative]::AlertsFrom($feedback) - $alertsBefore) -ge 1) 'The copy result must be announced'
    Assert ($copyFeedback -eq 'Diagnostics copied to the clipboard.') "Copy did not report success: '$copyFeedback'"
    Assert ($copied.TrimEnd() -eq $report.TrimEnd()) 'The clipboard must hold exactly the previewed report'
    if ([string]::IsNullOrEmpty($clipboardBefore)) { [SettingsNative]::ClearClipboard() } else { Set-Clipboard -Value $clipboardBefore }
    # The bounded local log exists, names the start and holds no personal data.
    $log = Join-Path $env:LOCALAPPDATA 'ElevenClock-rs\logs\elevenclock-rs.log'
    Assert (Test-Path $log) 'The local log was not created'
    $logText = Get-Content $log -Raw
    Assert ($logText -like '*ElevenClock-rs * started*') 'The log must record the start'
    Assert (-not $logText.ToLowerInvariant().Contains($env:USERNAME.ToLowerInvariant())) 'The log must not contain the user name'
    Assert ((Get-ChildItem (Split-Path $log) -Filter 'elevenclock-rs*.log' | Measure-Object -Property Length -Maximum).Maximum -le 1MB) 'A log file exceeds 1 MiB'
    Capture-Window $window 'support.png'
    [IO.File]::WriteAllText((Join-Path (Resolve-Path $OutputDirectory) 'support-report.txt'), $report)
    Press 0x22 0x11                # Ctrl+PageDown: back to Date and time
    $steps.support = 'Support status, previewed report (no user name or paths), bounded Refresh status, exact clipboard copy and bounded log verified'

    # Template import is delivered to this same window and preserves an open draft.
    $draftBefore = [SettingsNative]::Text((Control $window $PAGE.Date 1202))
    $preferencesBefore = [IO.File]::ReadAllText($preferences)
    $link = 'elevenclock://template?v=1&format=%25H%3A%25M&font=11&theme=dark'
    $sender = Start-Process $Executable -ArgumentList '--template', ('"' + $link + '"') -PassThru
    Assert ($sender.WaitForExit(10000) -and $sender.ExitCode -eq 0) 'Template second launch did not finish successfully'
    Pump 500
    Assert ([SettingsNative]::Settings($app.Id) -eq $window) 'Template must reuse the existing Settings window'
    Assert ([SettingsNative]::Text((Control $window $PAGE.Date 1202)) -eq $draftBefore) 'Receiving a template replaced unsaved edits'
    $received = [SettingsNative]::Text((Control $window $PAGE.Templates 1607))
    Assert ($received -like 'https://tjorim.github.io/ElevenClock-rs/#template=1*font=11*theme=dark') 'Template payload did not reach Settings'
    Assert ((Focused-Id $window) -eq 1608) 'Template arrival must focus its Review action'
    Capture-Window $window 'templates-received.png'
    Click (Control $window $PAGE.Templates 1608)
    Assert ([SettingsNative]::Text((Control $window $PAGE.Date 1202)) -eq '%H:%M') 'Review did not stage the format'
    Assert ([SettingsNative]::Text((Control $window $PAGE.Appearance 1303)) -eq '11') 'Review did not stage the font size'
    Assert ([SettingsNative]::SendMessageW((Control $window $PAGE.Appearance 1306), 0x0147, [IntPtr]::Zero, [IntPtr]::Zero) -eq [IntPtr]2) 'Review did not stage the dark theme'
    Assert ([IO.File]::ReadAllText($preferences) -eq $preferencesBefore) 'Review saved before Apply'
    Press 0x21 0x11; Press 0x21 0x11 # Date and time -> Templates (wrap backwards past Interaction)
    $templateOrder = @(1602,1604,1605,1601,1603,1606,1609,1610,1607,1608)
    [SettingsNative]::SendMessageW($window, 0x0028, (Control $window 0 1100), [IntPtr]1) | Out-Null
    foreach ($id in $templateOrder) { Press 9; Assert ((Focused-Id $window) -eq $id) "Templates Tab must reach $id" }
    $presetName = 'HarnessTemplate' + [guid]::NewGuid().ToString('N').Substring(0,16)
    [SettingsNative]::SetText((Control $window $PAGE.Templates 1601), $presetName)
    Click (Control $window $PAGE.Templates 1603)
    $library = Get-Content -LiteralPath $templatesFile -Raw | ConvertFrom-Json
    Assert ($library.presets.Count -eq 1 -and $library.presets[0].name -eq $presetName) 'Named preset was not saved'
    $templateClipboard = Get-Clipboard -Raw
    try {
        Click (Control $window $PAGE.Templates 1606)
        Assert ((Get-Clipboard -Raw).Trim() -eq $library.presets[0].link) 'Shared template must match the saved presentation'
    } finally { if ([string]::IsNullOrEmpty($templateClipboard)) { [SettingsNative]::ClearClipboard() } else { Set-Clipboard -Value $templateClipboard } }
    Click (Control $window 0 1104)
    Click (Control $window $PAGE.Templates 1604)
    Assert ([SettingsNative]::Text((Control $window $PAGE.Date 1202)) -eq '%H:%M') 'Saved preset did not load into the draft'
    Press 0x21 0x11; Press 0x21 0x11           # Load left us on Date and time: back to Templates
    Click-Confirm (Control $window $PAGE.Templates 1605) $window $false
    Assert (@((Get-Content -LiteralPath $templatesFile -Raw | ConvertFrom-Json).presets).Count -eq 1) 'Declining the delete confirmation must keep the preset'
    Click-Confirm (Control $window $PAGE.Templates 1605) $window $true
    Assert (@((Get-Content -LiteralPath $templatesFile -Raw | ConvertFrom-Json).presets).Count -eq 0) 'Delete did not remove the named preset'
    Assert ([IO.File]::ReadAllText($preferences) -eq $preferencesBefore) 'Template library actions wrote active preferences'
    $steps.templates = 'Second-instance link delivery, draft preservation, review, font/theme, keyboard order, save/load/delete and share clipboard passed'

    # 9. Reset stages defaults; nothing is saved until Apply.
    Click (Control $window 0 1104)
    Assert ([SettingsNative]::Text((Control $window $PAGE.Date 1202)) -eq '%H:%M' + "`n" + '%g%V.%u') 'Reset must stage the default format'
    Assert ((Get-Content $preferences -Raw) -like '*%y%V.%u*') 'Reset must not write preferences'
    Assert ([SettingsNative]::IsWindowEnabled((Control $window 0 1105))) 'Reset must leave Apply available'
    $steps.reset = 'Reset staged the defaults without saving'

    # 10. Capture, then close with the requested gesture.
    $rect = New-Object SettingsNative+Rect
    if (![SettingsNative]::GetWindowRect($window, [ref]$rect)) { throw 'Could not measure Settings window' }
    $bitmap = [Drawing.Bitmap]::new(($rect.Right - $rect.Left), ($rect.Bottom - $rect.Top))
    try {
        $graphics = [Drawing.Graphics]::FromImage($bitmap)
        try {
            $dc = $graphics.GetHdc()
            try { if (![SettingsNative]::PrintWindow($window, $dc, 2)) { throw 'Native dialog capture failed' } }
            finally { $graphics.ReleaseHdc($dc) }
        } finally { $graphics.Dispose() }
        $bitmap.Save((Join-Path (Resolve-Path $OutputDirectory) 'settings.png'), [Drawing.Imaging.ImageFormat]::Png)
    } finally { $bitmap.Dispose() }
    $os = Get-CimInstance Win32_OperatingSystem
    [ordered]@{
        os = $os.Caption
        version = $os.Version
        build = $os.BuildNumber
        dpi = $dpi
        title = 'ElevenClock-rs Settings'
        tabOrder = $expected
        steps = $steps
        closeGesture = $CloseGesture
        capture = 'PrintWindow of the actual native dialog'
        interactiveWindows11Acceptance = 'not performed by this CI harness'
        commit = $env:GITHUB_SHA
    } | ConvertTo-Json -Depth 4 | Tee-Object -FilePath (Join-Path $OutputDirectory 'context.json')
    Foreground $window
    switch ($CloseGesture) {
        'Window' { [SettingsNative]::SendMessageW($window, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null } # WM_CLOSE
        'Escape' { [SettingsNative]::KeyStroke(27, 0) }
        'Enter' { [SettingsNative]::KeyStroke(13, 0) } # OK is the default button: it applies the staged reset, then closes
        'Mnemonic' { [SettingsNative]::KeyStroke(67, 18) } # Alt+C: Cancel
    }
    # Closing Settings closes only the window: the clock keeps running.
    Wait-Settings $false 'Settings to close'
    Start-Sleep -Milliseconds 500
    $app.Refresh()
    if ($app.HasExited) { throw 'Closing Settings stopped the application; it must keep running' }
    $saved = Get-Content $preferences -Raw
    if ($CloseGesture -eq 'Enter') {
        Assert (($saved -like '*%g%V.%u*') -and ($saved -notlike '*%y%V.%u*')) 'OK must apply the staged reset before closing'
    } else {
        Assert ($saved -like '*%y%V.%u*') 'Closing without OK must discard the staged reset'
    }

    # 11. A second launch signals the existing process, shows Settings there and exits.
    $again = Start-Process $Executable -PassThru
    if (!$again.WaitForExit(15000)) { $again.Kill(); throw 'Second launch did not exit' }
    if ($again.ExitCode -ne 0) { throw "Second launch exit code $($again.ExitCode)" }
    Wait-Settings $true 'second launch to show Settings in the existing process'
    $windows = @(Get-Process -Name elevenclock-rs -ErrorAction SilentlyContinue | Where-Object { [SettingsNative]::Settings($_.Id) -ne [IntPtr]::Zero })
    if ($windows.Count -ne 1) { throw "Expected one Settings window, found $($windows.Count)" }

    # 12. Exit stops the application and releases everything it started.
    $exit = [SettingsNative]::GetDlgItem([SettingsNative]::Settings($app.Id), 1003)
    if ($exit -eq [IntPtr]::Zero) { throw 'Exit button not found' }
    [SettingsNative]::SendMessageW($exit, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero) | Out-Null
    if (!$app.WaitForExit(10000)) { throw 'Exit did not stop the application' }
    if ($app.ExitCode -ne 0) { throw 'Application reported failure on Exit' }
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    do {
        Start-Sleep -Milliseconds 100
        $left = @(Get-Process -Name elevenclock-rs -ErrorAction SilentlyContinue | Where-Object { $_.Id -notin $baseline })
    } while ($left.Count -gt 0 -and [DateTime]::UtcNow -lt $deadline)
    if ($left.Count -gt 0) { throw "Processes remained after Exit: $($left.Id -join ',')" }
} finally {
    # One failed cleanup must never skip restoration of the other saved data.
    $cleanupFailures = @()
    foreach ($cleanup in @(
        {
            if ($app) {
                $app.Refresh()
                if (!$app.HasExited) { $app.Kill(); $app.WaitForExit() }
                $app.Dispose()
            }
        },
        {
            if ($isolated) {
                $resolvedIsolated = [IO.Path]::GetFullPath($isolated)
                $tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
                if (!$resolvedIsolated.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase) -or (Split-Path $resolvedIsolated -Leaf) -notlike 'settings-smoke-*') { throw 'Unexpected isolated test directory' }
                Remove-Item -LiteralPath $resolvedIsolated -Recurse -Force -ErrorAction SilentlyContinue
            }
        },
        {
            if ($startupTouched) {
                Remove-ItemProperty -Path $runKey -Name $neighbour -ErrorAction SilentlyContinue
                Clear-Startup
                if ($null -ne $startupBackup.Run) { Set-ItemProperty -Path $runKey -Name $startupName -Value $startupBackup.Run }
                if ($null -ne $startupBackup.Approved) {
                    if (-not (Test-Path $approvedKey)) { New-Item -Path $approvedKey -Force | Out-Null }
                    Set-ItemProperty -Path $approvedKey -Name $startupName -Type Binary -Value ([byte[]]$startupBackup.Approved)
                }
            }
        },
        {
            if ($null -ne $backup) {
                New-Item -ItemType Directory -Path (Split-Path $preferences) -Force | Out-Null
                [IO.File]::WriteAllBytes($preferences, $backup)
            } elseif (Test-Path -LiteralPath $preferences) { Remove-Item -LiteralPath $preferences -Force }
        },
        {
            if ($null -ne $templatesBackup) {
                if (!(Test-Path -LiteralPath $templatesFile) -or [Convert]::ToBase64String([IO.File]::ReadAllBytes($templatesFile)) -ne [Convert]::ToBase64String($templatesBackup)) { [IO.File]::WriteAllBytes($templatesFile, $templatesBackup) }
            }
            elseif (Test-Path -LiteralPath $templatesFile) { Remove-Item -LiteralPath $templatesFile }
        }
    )) {
        try { & $cleanup } catch { $cleanupFailures += $_ }
    }
    if ($cleanupFailures.Count) { throw $cleanupFailures[0] }
}
