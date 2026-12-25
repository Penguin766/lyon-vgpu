//! A VM's setup media: a small ISO with Windows Setup's answer file
//! (`autounattend.xml`), the virtio drivers Setup needs to see the disk and
//! network (`$WinPEDriver$`, which Setup loads from the root of any drive),
//! and `lyon/` with what the first logon installs.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::assets::{self, GuestDrivers};
use crate::edition::Edition;

pub struct SetupOptions<'a> {
    pub computer_name: &'a str,
    pub user: &'a str,
    pub password: &'a str,
    pub locale: &'a str,
    pub keyboard: &'a str,
    pub time_zone: Option<&'a str>,
    /// The edition: its image and key for Setup, and a key the first logon
    /// installs if it changes after Setup.
    pub edition: Edition,
    pub install_gpu_driver: bool,
}

/// Builds `<vm_dir>/setup.iso` and returns its file name.
pub fn build_setup_media(
    vm_dir: &Path,
    drivers: &GuestDrivers,
    opts: &SetupOptions,
) -> Result<String> {
    let stage = vm_dir.join("setup-media");
    if stage.exists() {
        fs::remove_dir_all(&stage)?;
    }
    fs::create_dir_all(&stage)?;

    fs::write(stage.join("autounattend.xml"), autounattend(opts))?;

    let winpe = stage.join("$WinPEDriver$");
    for (name, folder) in &drivers.winpe {
        assets::copy_dir(folder, &winpe.join(name))?;
    }

    let lyon = stage.join("lyon");
    fs::create_dir_all(&lyon)?;
    // CRLF: it is read by Windows PowerShell.
    fs::write(lyon.join("firstlogon.ps1"), first_logon(opts).replace('\n', "\r\n"))?;
    fs::copy(&drivers.guest_agent_msi, lyon.join("qemu-ga-x86_64.msi"))?;
    let tools = lyon.join("tools");
    fs::create_dir_all(&tools)?;
    for (file, text) in crate::vm::GUEST_TOOLS {
        fs::write(tools.join(file), text.replace('\n', "\r\n"))?;
    }
    if let Some(dir) = &drivers.vk_pacing {
        assets::copy_dir(dir, &tools.join("vk-pacing"))?;
    }
    if opts.install_gpu_driver {
        assets::copy_dir(&drivers.viogpu3d, &lyon.join("viogpu3d"))?;
    }

    let iso = "setup.iso";
    let status = Command::new("xorriso")
        .args(["-as", "mkisofs", "-quiet", "-iso-level", "3", "-J", "-joliet-long", "-r"])
        .args(["-V", "LYON_SETUP", "-o"])
        .arg(vm_dir.join(iso))
        .arg(&stage)
        .output()
        .context("running xorriso (install libisoburn)")?;
    if !status.status.success() {
        bail!(
            "xorriso could not build the setup ISO:\n{}",
            String::from_utf8_lossy(&status.stderr)
        );
    }
    fs::remove_dir_all(&stage)?;
    Ok(iso.to_string())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn ps_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

const COMPONENT_ATTRS: &str = r#"processorArchitecture="amd64" publicKeyToken="31bf3856ad364e35" language="neutral" versionScope="nonSxS" xmlns:wcm="http://schemas.microsoft.com/WMIConfig/2002/State" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance""#;

pub fn autounattend(o: &SetupOptions) -> String {
    let a = COMPONENT_ATTRS;
    let user = xml_escape(o.user);
    let pw = xml_escape(o.password);
    let locale = xml_escape(o.locale);
    let keyboard = xml_escape(o.keyboard);
    let name = xml_escape(o.computer_name);
    let (image_key, image) = o.edition.image();
    let setup_key = o.edition.setup_key();
    let tz = o
        .time_zone
        .map(|t| format!("\n      <TimeZone>{}</TimeZone>", xml_escape(t)))
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<!-- Written by lyon-ctl. Installs onto the VM's own, empty virtio disk (disk 0). -->
<unattend xmlns="urn:schemas-microsoft-com:unattend">
  <settings pass="windowsPE">
    <component name="Microsoft-Windows-International-Core-WinPE" {a}>
      <SetupUILanguage><UILanguage>en-US</UILanguage></SetupUILanguage>
      <InputLocale>{keyboard}</InputLocale>
      <SystemLocale>{locale}</SystemLocale>
      <UILanguage>en-US</UILanguage>
      <UserLocale>{locale}</UserLocale>
    </component>
    <component name="Microsoft-Windows-Setup" {a}>
      <DiskConfiguration>
        <Disk wcm:action="add">
          <DiskID>0</DiskID>
          <WillWipeDisk>true</WillWipeDisk>
          <CreatePartitions>
            <CreatePartition wcm:action="add"><Order>1</Order><Type>EFI</Type><Size>260</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>2</Order><Type>MSR</Type><Size>16</Size></CreatePartition>
            <CreatePartition wcm:action="add"><Order>3</Order><Type>Primary</Type><Extend>true</Extend></CreatePartition>
          </CreatePartitions>
          <ModifyPartitions>
            <ModifyPartition wcm:action="add"><Order>1</Order><PartitionID>1</PartitionID><Format>FAT32</Format><Label>System</Label></ModifyPartition>
            <ModifyPartition wcm:action="add"><Order>2</Order><PartitionID>3</PartitionID><Format>NTFS</Format><Label>Windows</Label><Letter>C</Letter></ModifyPartition>
          </ModifyPartitions>
        </Disk>
      </DiskConfiguration>
      <ImageInstall>
        <OSImage>
          <InstallFrom>
            <MetaData wcm:action="add"><Key>{image_key}</Key><Value>{image}</Value></MetaData>
          </InstallFrom>
          <InstallTo><DiskID>0</DiskID><PartitionID>3</PartitionID></InstallTo>
        </OSImage>
      </ImageInstall>
      <UserData>
        <AcceptEula>true</AcceptEula>
        <ProductKey><Key>{setup_key}</Key><WillShowUI>OnError</WillShowUI></ProductKey>
      </UserData>
    </component>
  </settings>
  <settings pass="specialize">
    <component name="Microsoft-Windows-Shell-Setup" {a}>
      <ComputerName>{name}</ComputerName>{tz}
    </component>
    <component name="Microsoft-Windows-Deployment" {a}>
      <RunSynchronous>
        <!-- No BitLocker device encryption, which Windows 11 24H2 turns on by
             itself at the end of Setup: it would tie the disk to the VM's
             virtual TPM, and lose it with the TPM's state. -->
        <RunSynchronousCommand wcm:action="add">
          <Order>1</Order>
          <Path>reg add HKLM\SYSTEM\CurrentControlSet\Control\BitLocker /v PreventDeviceEncryption /t REG_DWORD /d 1 /f</Path>
        </RunSynchronousCommand>
      </RunSynchronous>
    </component>
  </settings>
  <settings pass="oobeSystem">
    <component name="Microsoft-Windows-International-Core" {a}>
      <InputLocale>{keyboard}</InputLocale>
      <SystemLocale>{locale}</SystemLocale>
      <UILanguage>en-US</UILanguage>
      <UserLocale>{locale}</UserLocale>
    </component>
    <component name="Microsoft-Windows-Shell-Setup" {a}>
      <OOBE>
        <HideEULAPage>true</HideEULAPage>
        <HideOEMRegistrationScreen>true</HideOEMRegistrationScreen>
        <HideOnlineAccountScreens>true</HideOnlineAccountScreens>
        <HideWirelessSetupInOOBE>true</HideWirelessSetupInOOBE>
        <HideLocalAccountScreen>true</HideLocalAccountScreen>
        <ProtectYourPC>3</ProtectYourPC>
      </OOBE>
      <UserAccounts>
        <LocalAccounts>
          <LocalAccount wcm:action="add">
            <Name>{user}</Name>
            <Group>Administrators</Group>
            <Password><Value>{pw}</Value><PlainText>true</PlainText></Password>
          </LocalAccount>
        </LocalAccounts>
      </UserAccounts>
      <AutoLogon>
        <Enabled>true</Enabled>
        <Username>{user}</Username>
        <Password><Value>{pw}</Value><PlainText>true</PlainText></Password>
        <LogonCount>1</LogonCount>
      </AutoLogon>
      <FirstLogonCommands>
        <SynchronousCommand wcm:action="add">
          <Order>1</Order>
          <CommandLine>cmd /c for %d in (D E F G H I J K L M N O P) do @if exist %d:\lyon\firstlogon.ps1 powershell -NoProfile -ExecutionPolicy Bypass -File %d:\lyon\firstlogon.ps1</CommandLine>
          <Description>lyon-vgpu first logon</Description>
        </SynchronousCommand>
      </FirstLogonCommands>
    </component>
  </settings>
</unattend>
"#
    )
}

pub fn first_logon(o: &SetupOptions) -> String {
    let gpu = if o.install_gpu_driver {
        r#"
Step 'Installing the viogpu3d GPU driver (Microsoft-signed)' {
  pnputil /add-driver (Join-Path $media 'viogpu3d\viogpu3d.inf') /install
}"#
    } else {
        ""
    };
    let edition = match o.edition.first_logon_key() {
        Some(key) => format!(
            r#"
Step 'Installing the edition key ({} after the next start)' {{
  cscript //nologo "$env:SystemRoot\System32\slmgr.vbs" /ipk {}
}}"#,
            o.edition.label(),
            ps_single_quote(key)
        ),
        None => String::new(),
    };
    format!(
        r#"# Written by lyon-ctl; runs once, at the first logon after Setup.
$ErrorActionPreference = 'Continue'
$media = Split-Path -Parent $MyInvocation.MyCommand.Path
New-Item -ItemType Directory -Force -Path C:\lyon | Out-Null
Start-Transcript -Path C:\lyon\firstlogon.log -Append | Out-Null

function Step($what, [scriptblock]$body) {{
  Write-Output "== $what"
  try {{ & $body 2>&1 | Out-String | Write-Output; Write-Output "exit $LASTEXITCODE" }}
  catch {{ Write-Output "failed: $_" }}
}}
{gpu}{edition}
Step 'Power: no sleep, no hibernation, no Fast Startup (real shutdowns only)' {{
  powercfg /change standby-timeout-ac 0
  powercfg /change monitor-timeout-ac 0
  powercfg /hibernate off
}}

Step 'lyon-agent (the clipboard, and the mouse for games)' {{
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $media 'tools\install.ps1')
}}

Step 'Microsoft Edge (WebGPU) in the Start menu' {{
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $media 'tools\edge-webgpu.ps1')
}}

Step 'Vulkan: Venus stays the first GPU (Dozen hidden)' {{
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $media 'tools\vk-drivers.ps1')
}}

if (Test-Path (Join-Path $media 'tools\vk-pacing\install.ps1')) {{
  Step 'Vulkan FIFO pacing layer (vsync for Vulkan programs)' {{
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $media 'tools\vk-pacing\install.ps1')
  }}
}}

# Last: the host takes the guest agent answering as "setup finished".
Step 'Installing the QEMU guest agent' {{
  Start-Process msiexec.exe -Wait -ArgumentList @('/i', (Join-Path $media 'qemu-ga-x86_64.msi'), '/qn', '/norestart', '/l*v', 'C:\lyon\qemu-ga-install.log')
}}

Stop-Transcript | Out-Null
Set-Content -Path C:\lyon\firstlogon.done -Value (Get-Date -Format o)
shutdown.exe /r /t 30 /c "lyon-vgpu: setup finished, restarting once"
"#
    )
}

/// The Windows name of the host's time zone, for the common ones.
pub fn windows_time_zone() -> Option<&'static str> {
    let link = fs::read_link("/etc/localtime").ok()?;
    let s = link.to_string_lossy();
    let iana = s.split("zoneinfo/").nth(1)?;
    Some(match iana {
        "UTC" | "Etc/UTC" => "UTC",
        "Europe/London" | "Europe/Dublin" | "Europe/Lisbon" => "GMT Standard Time",
        "Europe/Berlin" | "Europe/Amsterdam" | "Europe/Vienna" | "Europe/Rome"
        | "Europe/Stockholm" | "Europe/Zurich" | "Europe/Oslo" => "W. Europe Standard Time",
        "Europe/Paris" | "Europe/Brussels" | "Europe/Madrid" | "Europe/Copenhagen" => {
            "Romance Standard Time"
        }
        "Europe/Prague" | "Europe/Budapest" | "Europe/Belgrade" | "Europe/Bratislava"
        | "Europe/Ljubljana" => "Central Europe Standard Time",
        "Europe/Warsaw" | "Europe/Zagreb" | "Europe/Sarajevo" | "Europe/Skopje" => {
            "Central European Standard Time"
        }
        "Europe/Athens" | "Europe/Bucharest" => "GTB Standard Time",
        "Europe/Helsinki" | "Europe/Kyiv" | "Europe/Kiev" | "Europe/Riga" | "Europe/Sofia"
        | "Europe/Tallinn" | "Europe/Vilnius" => "FLE Standard Time",
        "Europe/Istanbul" => "Turkey Standard Time",
        "Europe/Moscow" => "Russian Standard Time",
        "America/New_York" | "America/Detroit" | "America/Toronto" => "Eastern Standard Time",
        "America/Chicago" | "America/Winnipeg" => "Central Standard Time",
        "America/Denver" | "America/Edmonton" => "Mountain Standard Time",
        "America/Phoenix" => "US Mountain Standard Time",
        "America/Los_Angeles" | "America/Vancouver" => "Pacific Standard Time",
        "America/Sao_Paulo" => "E. South America Standard Time",
        "Asia/Tokyo" => "Tokyo Standard Time",
        "Asia/Shanghai" | "Asia/Hong_Kong" => "China Standard Time",
        "Asia/Singapore" => "Singapore Standard Time",
        "Asia/Kolkata" => "India Standard Time",
        "Australia/Sydney" | "Australia/Melbourne" => "AUS Eastern Standard Time",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edition::{ENTERPRISE_LTSC_2024_SETUP_KEY, IOT_ENTERPRISE_LTSC_2024_KEY, PRO_SETUP_KEY};

    fn opts() -> SetupOptions<'static> {
        SetupOptions {
            computer_name: "win11",
            user: "a<b",
            password: "",
            locale: "en-US",
            keyboard: "0409:00000409",
            time_zone: Some("W. Europe Standard Time"),
            edition: Edition::Iot,
            install_gpu_driver: true,
        }
    }

    #[test]
    fn answer_file_escapes_and_targets_disk_zero() {
        let x = autounattend(&opts());
        assert!(x.contains("<Name>a&lt;b</Name>"));
        assert!(x.contains("<DiskID>0</DiskID>"));
        assert!(x.contains("<TimeZone>W. Europe Standard Time</TimeZone>"));
        assert!(x.contains(ENTERPRISE_LTSC_2024_SETUP_KEY));
        assert!(x.contains("<Key>/IMAGE/INDEX</Key><Value>1</Value>"));
        assert!(x.contains("PreventDeviceEncryption"));
        // One <unattend> root, balanced settings.
        assert_eq!(x.matches("<settings ").count(), x.matches("</settings>").count());
    }

    #[test]
    fn first_logon_installs_agent_last() {
        let s = first_logon(&opts());
        let gpu = s.find("viogpu3d.inf").unwrap();
        let key = s.find(IOT_ENTERPRISE_LTSC_2024_KEY).unwrap();
        let agent = s.find("qemu-ga-x86_64.msi").unwrap();
        let pacing = s.find(r"tools\vk-pacing\install.ps1").unwrap();
        let edge = s.find(r"tools\edge-webgpu.ps1").unwrap();
        let dozen = s.find(r"tools\vk-drivers.ps1").unwrap();
        assert!(gpu < agent && key < agent && pacing < agent && edge < agent && dozen < agent);
        // A step's braces come through the format! escaping single.
        assert!(s.contains("if (Test-Path (Join-Path $media 'tools\\vk-pacing\\install.ps1')) {\n"));
        assert_eq!(s.matches('{').count(), s.matches('}').count());
    }

    #[test]
    fn pro_by_name_and_key_without_a_second_key() {
        let o = SetupOptions { edition: Edition::Pro, ..opts() };
        let x = autounattend(&o);
        assert!(x.contains("<Key>/IMAGE/NAME</Key><Value>Windows 11 Pro</Value>"));
        assert!(x.contains(PRO_SETUP_KEY) && !x.contains(ENTERPRISE_LTSC_2024_SETUP_KEY));
        let s = first_logon(&o);
        assert!(!s.contains("slmgr"));
    }
}
