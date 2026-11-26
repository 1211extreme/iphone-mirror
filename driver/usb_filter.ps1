param(
    [Parameter(Mandatory)][ValidateSet("bind", "restore")][string]$Action,
    [Parameter(Mandatory)][string]$InstanceId,
    [Parameter(Mandatory)][string]$ResultPath,
    [Parameter(Mandatory)][string]$BundledDir,
    [Parameter(Mandatory)][string[]]$DriverHashes
)
$ErrorActionPreference = "Stop"

$progressPath = [IO.Path]::ChangeExtension($ResultPath, "progress")
$progress = $null
function Update-InstallProgress([int]$percent) {
    if ($null -eq $progress) { return }
    try {
        $bytes = [Text.Encoding]::ASCII.GetBytes($percent.ToString())
        $progress.Position = 0
        $progress.Write($bytes, 0, $bytes.Length)
        $progress.SetLength($bytes.Length)
        $progress.Flush()
    } catch {}
}
$result = [ordered]@{ action = $Action; instance = $InstanceId; ok = $false; message = ""; backup = $null; rolledBack = $false; reboot = $false; steps = @() }
function Step([string]$text) {
    $result.steps += $text
}
function Finish {
    $json = [Text.Encoding]::UTF8.GetBytes(($result | ConvertTo-Json -Depth 6))
    $file = [IO.File]::Open($ResultPath, 'CreateNew', 'Write', 'Read')
    try { $file.Write($json, 0, $json.Length) } finally { $file.Dispose() }
}

try {
    Add-Type -TypeDefinition @"
using System; using System.Runtime.InteropServices;
public static class PlNewDev {
  [DllImport("newdev.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern bool UpdateDriverForPlugAndPlayDevices(IntPtr hwnd, string hardwareId, string infPath, uint flags, out bool reboot);

  [StructLayout(LayoutKind.Sequential)]
  struct DeviceInfo {
    public int Size;
    public Guid ClassGuid;
    public uint DevInst;
    public UIntPtr Reserved;
  }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct InstallParams {
    public int Size;
    public uint Flags, FlagsEx;
    public IntPtr Parent, Callback, Context, Queue;
    public UIntPtr ClassReserved;
    public uint Reserved;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)] public string DriverPath;
  }
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  struct DriverInfo {
    public int Size;
    public uint DriverType;
    public UIntPtr Reserved;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Description;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Manufacturer;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 256)] public string Provider;
    public System.Runtime.InteropServices.ComTypes.FILETIME Date;
    public ulong Version;
  }
  [DllImport("setupapi.dll", SetLastError = true)]
  static extern IntPtr SetupDiCreateDeviceInfoList(IntPtr classGuid, IntPtr window);
  [DllImport("setupapi.dll", SetLastError = true)]
  static extern bool SetupDiDestroyDeviceInfoList(IntPtr list);
  [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool SetupDiOpenDeviceInfo(IntPtr list, string instance, IntPtr window, uint flags, ref DeviceInfo device);
  [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool SetupDiGetDeviceInstallParams(IntPtr list, ref DeviceInfo device, ref InstallParams options);
  [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool SetupDiSetDeviceInstallParams(IntPtr list, ref DeviceInfo device, ref InstallParams options);
  [DllImport("setupapi.dll", SetLastError = true)]
  static extern bool SetupDiBuildDriverInfoList(IntPtr list, ref DeviceInfo device, uint type);
  [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  static extern bool SetupDiEnumDriverInfo(IntPtr list, ref DeviceInfo device, uint type, uint index, ref DriverInfo driver);
  [DllImport("newdev.dll", SetLastError = true)]
  static extern bool DiInstallDevice(IntPtr window, IntPtr list, ref DeviceInfo device, ref DriverInfo driver, uint flags, out bool reboot);

  public static int BindCompatible(string instance, string inf, out bool reboot) {
    const uint CompatibleDriver = 2, SingleInf = 0x10000, IncludeExcluded = 0x800;
    reboot = false;
    IntPtr list = SetupDiCreateDeviceInfoList(IntPtr.Zero, IntPtr.Zero);
    if (list == new IntPtr(-1)) return Marshal.GetLastWin32Error();
    try {
      var device = new DeviceInfo { Size = Marshal.SizeOf(typeof(DeviceInfo)) };
      var options = new InstallParams { Size = Marshal.SizeOf(typeof(InstallParams)) };
      var driver = new DriverInfo { Size = Marshal.SizeOf(typeof(DriverInfo)) };
      if (!SetupDiOpenDeviceInfo(list, instance, IntPtr.Zero, 0, ref device) ||
          !SetupDiGetDeviceInstallParams(list, ref device, ref options)) return Marshal.GetLastWin32Error();
      options.Flags |= SingleInf;
      options.FlagsEx |= IncludeExcluded;
      options.DriverPath = inf;
      if (!SetupDiSetDeviceInstallParams(list, ref device, ref options) ||
          !SetupDiBuildDriverInfoList(list, ref device, CompatibleDriver) ||
          !SetupDiEnumDriverInfo(list, ref device, CompatibleDriver, 0, ref driver) ||
          !DiInstallDevice(IntPtr.Zero, list, ref device, ref driver, 0, out reboot))
        return Marshal.GetLastWin32Error();
      return 0;
    } finally { SetupDiDestroyDeviceInfoList(list); }
  }
}
"@

    $principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "Administrator rights are required." }
    try { $progress = [IO.File]::Open($progressPath, 'CreateNew', 'Write', 'Read') } catch {}
    Update-InstallProgress 8
    if ($InstanceId -notmatch '^USB\\VID_05AC&PID_(12[0-9A-F]{2})\\[^&\\]+$') { throw "Not an Apple composite device: $InstanceId" }
    $devPid = $Matches[1].ToUpper()

    $enumRoot = "HKLM:\SYSTEM\CurrentControlSet\Enum"
    $parentKey = Join-Path $enumRoot $InstanceId
    if (-not (Test-Path $parentKey)) { throw "Device not found. Plug it in and try again." }
    $hwid = ($InstanceId -split '\\')[0..1] -join '\'   
    $connected = @(Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -like "$hwid\*" })
    if ($connected.Count -ne 1 -or $connected[0].InstanceId -ne $InstanceId) {
        throw "Connect only the iPhone you intend to set up."
    }
    $setupRoot = Join-Path $env:ProgramFiles "Device Mirror Driver Setup"
    $setup = New-Item -ItemType Directory -Force -Path $setupRoot
    if ($setup.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Unexpected driver setup folder." }

    function Get-State {
        $p = Get-ItemProperty $parentKey
        $inf = (Get-PnpDeviceProperty -InstanceId $InstanceId -KeyName 'DEVPKEY_Device_DriverInfPath' -ErrorAction SilentlyContinue).Data
        $kids = @()
        Get-PnpDevice -PresentOnly | Where-Object { $_.InstanceId -like "USB\VID_05AC&PID_$devPid&MI_*" } | ForEach-Object {
            $parent = (Get-PnpDeviceProperty -InstanceId $_.InstanceId -KeyName 'DEVPKEY_Device_Parent' -ErrorAction SilentlyContinue).Data
            if ($parent -eq $InstanceId) {
                $k = Get-ItemProperty (Join-Path $enumRoot $_.InstanceId)
                $kids += [ordered]@{ instance = $_.InstanceId; service = $k.Service; upperFilters = @($k.UpperFilters | Where-Object { $_ }); lowerFilters = @($k.LowerFilters | Where-Object { $_ }) }
            }
        }
        [ordered]@{
            parent   = [ordered]@{ instance = $InstanceId; service = $p.Service; driver = $p.Driver; inf = $inf; upperFilters = @($p.UpperFilters | Where-Object { $_ }); lowerFilters = @($p.LowerFilters | Where-Object { $_ }) }
            children = $kids
        }
    }
    function Remove-LibusbFilters($state) {
        foreach ($node in (@($state.parent) + @($state.children))) {
            $key = Join-Path $enumRoot $node.instance
            foreach ($field in 'UpperFilters', 'LowerFilters') {
                $filters = @($node[$field] | Where-Object { $_ })
                if ($filters -notcontains 'libusb0') { continue }
                $remaining = @($filters | Where-Object { $_ -ne 'libusb0' })
                if ($remaining.Count) {
                    Set-ItemProperty -LiteralPath $key -Name $field -Type MultiString -Value $remaining
                } else {
                    Remove-ItemProperty -LiteralPath $key -Name $field
                }
                Step "removed libusb0 from $field on $($node.instance)"
            }
        }
    }
    function Read-InfText([string]$path) {
        $b = [IO.File]::ReadAllBytes($path)
        $t = if ($b.Length -ge 2 -and $b[0] -eq 0xFE -and $b[1] -eq 0xFF) { [Text.Encoding]::BigEndianUnicode.GetString($b) }
             elseif ($b.Length -ge 2 -and (($b[0] -eq 0xFF -and $b[1] -eq 0xFE) -or $b[1] -eq 0)) { [Text.Encoding]::Unicode.GetString($b) }
             else { [Text.Encoding]::UTF8.GetString($b) }
        (($t -split "\r?\n") | ForEach-Object { $_ -replace ';.*$', '' }) -join "`n"
    }
    function Find-OemInf([scriptblock]$match) {
        $infs = Get-ChildItem (Join-Path $env:WINDIR "INF") -Filter "oem*.inf" -File -ErrorAction SilentlyContinue |
            Sort-Object { [int]($_.BaseName -replace '\D', '') } -Descending
        foreach ($f in $infs) {
            $t = Read-InfText $f.FullName
            if ($t -match "VID_05AC&PID_$devPid(?![0-9A-F&])" -and (& $match $t)) { return $f.Name }
        }
        return $null
    }
    function Find-LibusbInf { Find-OemInf { param($t) $t -match 'AddService\s*=\s*"?libusb0\b' } }
    function Find-AppleInf { Find-OemInf { param($t) $t -match 'AppleUSB_CCGPDriverInstall' } }
    function Remove-MirrorPackage([string]$inf) {
        if ($inf -notmatch '^oem[0-9]+\.inf$') { return }
        $path = Join-Path $env:WINDIR "INF\$inf"
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return }
        $text = Read-InfText $path
        if ($text -notmatch '(?m)^\s*SourceName\s*=\s*"(?:iPhone Mirror|Device Mirror|Mirror USB) driver"\s*$' -or
            $text -notmatch "VID_05AC&PID_$devPid(?![0-9A-F&])" -or
            $text -notmatch 'AddService\s*=\s*"?libusb0\b') { return }
        pnputil /delete-driver $inf | Out-Null
        if ($LASTEXITCODE -eq 0) {
            Step "removed the unused Device Mirror package $inf"
            Repair-DriverCerts
        } else {
            Step "Windows kept the Device Mirror package $inf (exit $LASTEXITCODE)"
            $result.packageRetained = $true
        }
    }
    function Bind([string]$inf) {
        $path = Join-Path $env:WINDIR "INF\$inf"
        $once = {
            $reboot = $false
            $ok = [PlNewDev]::UpdateDriverForPlugAndPlayDevices([IntPtr]::Zero, $hwid, $path, 1, [ref]$reboot)
            if ($reboot) { $result.reboot = $true }
            if ($ok) { 0 } else { [Runtime.InteropServices.Marshal]::GetLastWin32Error() }
        }
        $code = & $once
        if ($code -eq 259) { $code = Invoke-WithAppleServicePaused $once }  
        return $code
    }
    function Restore-UsbDriver {
        $apple = Find-AppleInf
        if ($apple) {
            $code = Bind $apple
            if ($code -eq 0) { Step "bound Apple driver $apple"; return 0 }
            Step "could not bind Apple driver $apple (error $code)"
        }
        $inbox = Join-Path $env:WINDIR 'INF\usb.inf'
        $reboot = $false
        $code = [PlNewDev]::BindCompatible($InstanceId, $inbox, [ref]$reboot)
        if ($reboot) { $result.reboot = $true }
        if ($code -eq 0) { Step "bound Windows USB Composite Device driver" }
        return $code
    }
    function Invoke-WithAppleServicePaused([scriptblock]$work) {
        $paused = @(Get-Service -ErrorAction SilentlyContinue | Where-Object { $_.DisplayName -like "Apple Mobile Device*" -and $_.Status -eq "Running" })
        foreach ($svc in $paused) {
            Step "pausing $($svc.DisplayName) so Windows can switch the driver"
            Stop-Service -Name $svc.Name -Force -ErrorAction SilentlyContinue
        }
        try {
            Start-Sleep -Milliseconds 1500
            return (& $work)
        } finally {
            foreach ($svc in $paused) {
                Start-Service -Name $svc.Name -ErrorAction SilentlyContinue
                Step "started $($svc.DisplayName) again"
            }
        }
    }
    function Remove-CertWithKey([string]$store, [string]$thumb) {
        $path = "Cert:\LocalMachine\$store\$thumb"
        if (-not (Test-Path -LiteralPath $path)) { return }
        if ($store -eq "My") {
            try { Remove-Item -Path $path -DeleteKey -Force -ErrorAction Stop; return } catch {}
            try {
                $c = Get-Item -LiteralPath $path
                $k = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($c)
                if ($k -is [Security.Cryptography.RSACng]) { $k.Key.Delete() }
                elseif ($k -is [Security.Cryptography.RSACryptoServiceProvider]) { $k.PersistKeyInCsp = $false; $k.Clear() }
            } catch {}
        }
        Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
    }
    function Remove-DriverCert([string]$thumb) {
        foreach ($store in "Root", "TrustedPublisher", "My") { Remove-CertWithKey $store $thumb }
    }
    function Repair-DriverCerts {
        Get-ChildItem "Cert:\LocalMachine\My" -ErrorAction SilentlyContinue | Where-Object { $_.Subject -match '^CN=(?:iPhone Mirror|Device Mirror|Mirror USB) \(' } | ForEach-Object {
            Remove-CertWithKey "My" $_.Thumbprint
            Step "removed a leftover Device Mirror signing key ($($_.Thumbprint.Substring(0, 8)))"
        }
        $used = @{}
        Get-ChildItem "$env:WINDIR\System32\DriverStore\FileRepository" -Directory -Filter "device_mirror_usb_*" -ErrorAction SilentlyContinue | ForEach-Object {
            Get-ChildItem $_.FullName -Filter "*.cat" -File -ErrorAction SilentlyContinue | ForEach-Object {
                $s = Get-AuthenticodeSignature -FilePath $_.FullName -ErrorAction SilentlyContinue
                if ($s.SignerCertificate) { $used[$s.SignerCertificate.Thumbprint] = $true }
            }
        }
        foreach ($store in "Root", "TrustedPublisher") {
            Get-ChildItem "Cert:\LocalMachine\$store" -ErrorAction SilentlyContinue | Where-Object { $_.Subject -match '^CN=(?:iPhone Mirror|Device Mirror|Mirror USB) \(' -and -not $used[$_.Thumbprint] } | ForEach-Object {
                Remove-CertWithKey $store $_.Thumbprint
                Step "removed an unused Device Mirror certificate from $store ($($_.Thumbprint.Substring(0, 8)))"
            }
        }
    }

    function New-LibusbPackage {
        $family = if ($devPid -eq "12AB") { "iPad" } elseif ($devPid -eq "12A8") { "iPhone" } else { "Apple device" }
        $pkg = Join-Path $setupRoot "package-$devPid-$([guid]::NewGuid())"
        $files = @('amd64\libusb0.sys', 'amd64\libusb0.dll', 'x86\libusb0_x86.dll')
        try {
            New-Item -ItemType Directory -Force -Path (Join-Path $pkg "amd64"), (Join-Path $pkg "x86") | Out-Null
            for ($i = 0; $i -lt $files.Length; $i++) {
                $copy = Join-Path $pkg $files[$i]
                Copy-Item -LiteralPath (Join-Path $BundledDir $files[$i]) -Destination $copy
                if ((Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash -ne $DriverHashes[$i]) {
                    throw "The bundled driver failed its integrity check."
                }
                $sig = Get-AuthenticodeSignature -LiteralPath $copy
                if ($sig.Status -ne "Valid") { throw "The bundled driver signature was not accepted ($($sig.Status))." }
            }
        } catch {
            Remove-Item -LiteralPath $pkg -Recurse -Force -ErrorAction SilentlyContinue
            throw
        }
        $sys = Join-Path $pkg $files[0]
        $name = "device_mirror_usb_$($devPid.ToLower())"
        $date = (Get-Item $sys).VersionInfo
        $ver = "{0}.{1}.{2}.{3}" -f $date.FileMajorPart, $date.FileMinorPart, $date.FileBuildPart, $date.FilePrivatePart
        $inf = @"
; $name.inf - libusb-win32 device driver for $family (VID_05AC&PID_$devPid)
; Generated by Device Mirror. libusb-win32 is (c) libusb-win32 contributors, GNU LGPL.
[Strings]
DeviceName = "$family (iPhone Mirror)"
VendorName = "Apple, Inc."
SourceName = "iPhone Mirror driver"
DeviceID   = "VID_05AC&PID_$devPid"
DeviceGUID = "{$([guid]::NewGuid().ToString().ToUpper())}"

[Version]
Signature   = "`$Windows NT`$"
Class       = "libusb-win32 devices"
ClassGuid   = {EB781AAF-9C70-4523-A5DF-642A87ECA567}
Provider    = "libusb-win32"
CatalogFile = $name.cat
DriverVer   = $(Get-Date -Format "MM/dd/yyyy"), $ver

[ClassInstall32]
Addreg = libusb_class_install_add_reg

[libusb_class_install_add_reg]
HKR,,,0,"libusb-win32 devices"
HKR,,Icon,,-20

[Manufacturer]
%VendorName% = Devices, NTAMD64

[SourceDisksNames]
1 = %SourceName%

[SourceDisksFiles.amd64]
libusb0.sys     = 1,amd64
libusb0.dll     = 1,amd64
libusb0_x86.dll = 1,x86

[DestinationDirs]
libusb_files_sys       = 10,system32\drivers
libusb_files_dll       = 10,system32
libusb_files_dll_wow64 = 10,syswow64

[libusb_files_sys]
libusb0.sys

[libusb_files_dll]
libusb0.dll

[libusb_files_dll_wow64]
libusb0.dll, libusb0_x86.dll

[LIBUSB_WIN32_DEV.NTAMD64]
CopyFiles = libusb_files_sys, libusb_files_dll, libusb_files_dll_wow64
FeatureScore = 0x6F

[LIBUSB_WIN32_DEV.NTAMD64.HW]
DelReg = libusb_del_reg_hw
AddReg = libusb_add_reg_hw

[LIBUSB_WIN32_DEV.NTAMD64.Services]
AddService = libusb0, 0x00000002, libusb_add_service

[libusb_del_reg_hw]
HKR,,LowerFilters
HKR,,UpperFilters

[libusb_add_reg_hw]
HKR,,SurpriseRemovalOK,0x00010001,1
HKR,,DeviceInterfaceGUIDs,0x00010000,%DeviceGUID%

[libusb_add_service]
DisplayName   = "libusb-win32 - Kernel Driver $ver"
ServiceType   = 1
StartType     = 3
ErrorControl  = 0
ServiceBinary = %12%\libusb0.sys

[Devices.NTAMD64]
%DeviceName% = LIBUSB_WIN32_DEV.NTAMD64, USB\%DeviceID%
"@
        $infPath = Join-Path $pkg "$name.inf"
        Set-Content -Path $infPath -Value $inf -Encoding ASCII
        Step "wrote $name.inf for PID $devPid"

        $catPath = Join-Path $pkg "$name.cat"
        New-FileCatalog -Path $pkg -CatalogFilePath $catPath -CatalogVersion 2.0 | Out-Null

        $cert = New-SelfSignedCertificate -Type CodeSigningCert -Subject "CN=iPhone Mirror ($family $devPid)" `
            -CertStoreLocation "Cert:\LocalMachine\My" -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 `
            -KeyExportPolicy NonExportable -NotAfter (Get-Date).AddYears(20)
        try {
            $cer = Join-Path $pkg "$name.cer"
            Export-Certificate -Cert $cert -FilePath $cer | Out-Null
            Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\Root" | Out-Null
            Import-Certificate -FilePath $cer -CertStoreLocation "Cert:\LocalMachine\TrustedPublisher" | Out-Null
            $signed = Set-AuthenticodeSignature -FilePath $catPath -Certificate $cert -HashAlgorithm SHA256
            if (-not $signed.SignerCertificate -or $signed.SignerCertificate.Thumbprint -ne $cert.Thumbprint) {
                throw "Signing the driver catalog failed: $($signed.StatusMessage)"
            }
            $check = Get-AuthenticodeSignature -FilePath $catPath
            if ($check.Status -ne "Valid") {
                throw "The signed driver catalog does not verify ($($check.Status)): $($check.StatusMessage)"
            }
        } catch {
            Remove-DriverCert $cert.Thumbprint
            Remove-Item $pkg -Recurse -Force -ErrorAction SilentlyContinue
            throw
        } finally {
            Remove-CertWithKey "My" $cert.Thumbprint
        }
        if (Test-Path -LiteralPath "Cert:\LocalMachine\My\$($cert.Thumbprint)") {
            Remove-DriverCert $cert.Thumbprint
            throw "Windows did not delete the temporary signing key; nothing was installed."
        }
        Step "signed the package (certificate $($cert.Thumbprint.Substring(0, 8)), private key deleted)"
        $result.certificate = $cert.Thumbprint
        $result.package = $pkg
        return [pscustomobject]@{ inf = $infPath; thumbprint = $cert.Thumbprint }
    }

    function Wait-Service([string]$service) {
        Step "waiting for the device to restart with $service"
        $deadline = (Get-Date).AddSeconds(25)
        do {
            Start-Sleep -Milliseconds 800
            $dev = Get-PnpDevice -InstanceId $InstanceId -ErrorAction SilentlyContinue
            $svc = (Get-ItemProperty $parentKey -ErrorAction SilentlyContinue).Service
            if ($dev -and $dev.Status -eq "OK" -and $svc -eq $service) { return $true }
        } while ((Get-Date) -lt $deadline)
        return $false
    }

    $before = Get-State
    $backupDir = Join-Path $setupRoot "backups"
    New-Item -ItemType Directory -Force -Path $backupDir | Out-Null
    $backup = Join-Path $backupDir ("{0}-{1}-{2}.json" -f $Action, ($InstanceId -split '\\')[-1], (Get-Date -Format "yyyyMMdd-HHmmss"))
    ($before | ConvertTo-Json -Depth 6) | Set-Content -Path $backup -Encoding UTF8
    $result.backup = $backup
    Step "backup saved"
    Update-InstallProgress 24
    if ($Action -eq "bind") { Repair-DriverCerts }

    switch ($Action) {
        "bind" {
            $inf = Find-LibusbInf
            $infPath = $null
            $addedCert = $null
            if ($inf) {
                $infPath = Join-Path $env:WINDIR "INF\$inf"
                Step "using driver package $inf"
            } else {
                $built = New-LibusbPackage
                $infPath = $built.inf
                $addedCert = $built.thumbprint
                $inf = Split-Path -Leaf $infPath
            }
            Update-InstallProgress 50
            Remove-LibusbFilters $before
            $install = {
                $reboot = $false
                $ok = [PlNewDev]::UpdateDriverForPlugAndPlayDevices([IntPtr]::Zero, $hwid, $infPath, 1, [ref]$reboot)
                if ($reboot) { $result.reboot = $true }
                if ($ok) { 0 } else { [Runtime.InteropServices.Marshal]::GetLastWin32Error() }
            }
            $code = & $install
            if ($code -eq 259) {
                $code = Invoke-WithAppleServicePaused $install
            }
            if ($code -ne 0 -and $addedCert) {
                Remove-DriverCert $addedCert
                Remove-Item -LiteralPath (Split-Path -Parent $infPath) -Recurse -Force -ErrorAction SilentlyContinue
                Step "removed the certificate and package made for this attempt"
            }
            if ($code -eq 259) {
                throw "Windows could not switch the driver because another program has the device open (error 259). Close other apps using the iPhone, reconnect the cable and retry."
            }
            if ($code -ne 0) {
                throw "Windows could not install the libusb-win32 driver (error $code)."
            }
            Step "installed $inf as the device driver"
            if ($infPath -and $addedCert) {
                Remove-Item -LiteralPath (Split-Path -Parent $infPath) -Recurse -Force -ErrorAction SilentlyContinue
            }
            Update-InstallProgress 80
            if ($result.reboot) {
                $result.message = "The driver is installed, but Windows needs a restart to finish. Restart Windows, then plug the device in again."
                $result.after = Get-State
                $result.ok = $true
                return
            }
            if (-not (Wait-Service "libusb0")) {
                $back = (Restore-UsbDriver) -eq 0 -and (($result.reboot) -or (Wait-Service "usbccgp"))
                $result.rolledBack = $back
                if ($back) { throw "The mirroring driver did not start. The normal USB driver was restored." }
                throw "The mirroring driver did not start and the normal USB driver could not be restored. Reconnect the iPhone and choose Remove driver."
            }
            $result.message = "USB Direct driver installed."
        }
        "restore" {
            $replaced = $before.parent.service -eq "libusb0"
            Update-InstallProgress 50
            Remove-LibusbFilters $before
            if ($replaced) {
                $code = Restore-UsbDriver
                if ($code -eq 259) { throw "Windows could not switch the driver because another program has the device open (error 259). Close TikTok LIVE Studio and other capture apps, unplug the cable, plug it in again and retry." }
                if ($code -ne 0) { throw "Windows could not restore the normal USB driver (error $code)." }
                if ($result.reboot) {
                    $result.message = "Restart Windows to finish restoring the normal USB driver."
                    $result.after = Get-State
                    $result.ok = $true
                    return
                }
            } else {
                pnputil /restart-device "$InstanceId" | Out-Null
                if ($LASTEXITCODE -ne 0) { throw "Windows could not restart the iPhone. Unplug and reconnect the cable." }
            }
            Update-InstallProgress 80
            $service = if ($replaced) { "usbccgp" } else { $before.parent.service }
            if (-not (Wait-Service $service)) { throw "The iPhone did not restart. Unplug and reconnect the cable." }
            if ($replaced) { Remove-MirrorPackage $before.parent.inf }
            $result.message = "Normal USB driver restored."
        }
    }
    Update-InstallProgress 95
    $result.after = Get-State
    if ($Action -eq 'restore') {
        foreach ($node in (@($result.after.parent) + @($result.after.children))) {
            if ($node.upperFilters -contains 'libusb0' -or $node.lowerFilters -contains 'libusb0') {
                throw "A USB mirroring filter remains. Reconnect the iPhone and try again."
            }
        }
    }
    $result.ok = $true
} catch {
    $result.message = $_.Exception.Message
} finally {
    if ($progress) { $progress.Dispose() }
    Finish
}
