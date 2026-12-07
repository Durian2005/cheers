Option Explicit

' Silent entry point for the desktop shortcut.
'
' All logic lives in launch.ps1. This file exists only so that double-clicking
' the shortcut does not flash a console window: wscript.exe hosts it without a
' console, and it starts PowerShell hidden with the window style 0.
'
' Every click asks launch.ps1 for one window: the first is the main window, the
' following ones get their own local profile. The server is started once.
'
' Keep this file pure ASCII with CRLF line endings and no BOM - a BOM makes the
' first line fail to parse and the script exits silently.

Dim fso, sh, root, ps1, cmd

Set fso = CreateObject("Scripting.FileSystemObject")
Set sh = CreateObject("WScript.Shell")

root = fso.GetParentFolderName(WScript.ScriptFullName)
ps1 = fso.BuildPath(root, "launch.ps1")

If Not fso.FileExists(ps1) Then
  MsgBox "launch.ps1 not found:" & vbCrLf & ps1, 16, "PeerLine"
  WScript.Quit 1
End If

sh.CurrentDirectory = root
cmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File """ & ps1 & """"
sh.Run cmd, 0, False
