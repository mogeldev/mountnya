; MountNya - NSIS hooks (WinFsp + SSHFS-Win are installed alongside)
;
; The MSIs ship as resources in the install directory under "deps\".
; They are only installed if the component is missing. Dependencies are
; deliberately not removed on uninstall: WinFsp is often used by other programs.

!macro NSIS_HOOK_POSTINSTALL
  ; ---- WinFsp -------------------------------------------------------
  IfFileExists "$PROGRAMFILES64\WinFsp\bin\winfsp-x64.dll" MountNya_winfsp_done
    DetailPrint "MountNya: installing WinFsp ..."
    nsExec::ExecToStack 'msiexec.exe /i "$INSTDIR\deps\winfsp.msi" /qn /norestart'
    Pop $0
    Pop $1
    DetailPrint "MountNya: WinFsp setup finished ($0)"
  MountNya_winfsp_done:

  ; ---- SSHFS-Win ----------------------------------------------------
  IfFileExists "$PROGRAMFILES64\SSHFS-Win\bin\sshfs-win.exe" MountNya_sshfs_done
    DetailPrint "MountNya: installing SSHFS-Win ..."
    nsExec::ExecToStack 'msiexec.exe /i "$INSTDIR\deps\sshfs-win.msi" /qn /norestart'
    Pop $0
    Pop $1
    DetailPrint "MountNya: SSHFS-Win setup finished ($0)"
  MountNya_sshfs_done:
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Deliberately do not delete drives: "net use /persistent:no" makes all
  ; MountNya drives disappear at sign-out at the latest, and we do not want
  ; to touch any other network drives of the user.
  DetailPrint "MountNya: drives are disconnected at sign-out."
!macroend
