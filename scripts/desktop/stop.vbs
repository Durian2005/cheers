Option Explicit

' Silent entry point for stop.ps1 - closes the client and the signalling server.
' Same rules as launch.vbs: pure ASCII, CRLF, no BOM.

Dim fso, sh, root, ps1, cmd

Set fso = CreateObject("Scripting.FileSystemObject")
Set sh = CreateObject("WScript.Shell")

root = fso.GetParentFolderName(WScript.ScriptFullName)
ps1 = fso.BuildPath(root, "stop.ps1")

If Not fso.FileExists(ps1) Then
  MsgBox "stop.ps1 not found:" & vbCrLf & ps1, 16, "PeerLine"
  WScript.Quit 1
End If

sh.CurrentDirectory = root
cmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File """ & ps1 & """"
sh.Run cmd, 0, False
