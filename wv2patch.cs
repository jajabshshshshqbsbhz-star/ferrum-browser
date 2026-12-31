using System;
using System.Runtime.InteropServices;
using System.IO;

public static class Wv2Patch {
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  static extern IntPtr LoadLibraryExW(string path, IntPtr h, uint flags);
  public delegate bool EnumResNameProc(IntPtr hMod, IntPtr lpszType, IntPtr lpszName, IntPtr lParam);
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  static extern bool EnumResourceNamesW(IntPtr hModule, IntPtr lpszType, EnumResNameProc lpEnumFunc, IntPtr lParam);
  [DllImport("kernel32.dll", SetLastError=true)]
  static extern bool FreeLibrary(IntPtr hModule);
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  static extern IntPtr BeginUpdateResourceW(string pFileName, bool bDeleteExistingResources);
  [DllImport("kernel32.dll", SetLastError=true)]
  static extern bool UpdateResourceW(IntPtr hUpdate, IntPtr lpType, IntPtr lpName, ushort wLanguage, byte[] lpData, uint cbData);
  [DllImport("kernel32.dll", SetLastError=true)]
  static extern bool EndUpdateResourceW(IntPtr hUpdate, bool fDiscard);

  public static int ReplaceUtf16(string file, string find, string repl) {
    byte[] data = File.ReadAllBytes(file);
    byte[] f = System.Text.Encoding.Unicode.GetBytes(find);
    byte[] r = System.Text.Encoding.Unicode.GetBytes(repl);
    int count = 0;
    for (int i = 0; i <= data.Length - f.Length; i++) {
      bool ok = true;
      for (int j = 0; j < f.Length; j++) { if (data[i + j] != f[j]) { ok = false; break; } }
      if (ok) {
        for (int j = 0; j < f.Length; j++) data[i + j] = 0;
        Array.Copy(r, 0, data, i, r.Length);
        count++; i += f.Length - 1;
      }
    }
    File.WriteAllBytes(file, data);
    return count;
  }

  public static string PatchIcon(string exePath, byte[] icoBytes) {
    int count = BitConverter.ToUInt16(icoBytes, 4);
    if (count < 1) return "ico has no images";
    // ICONDIR = 6 bytes; ICONDIRENTRY starts at offset 6 (16 bytes):
    // 6 bWidth, 7 bHeight, 8 bColorCount, 9 bReserved, 10 wPlanes, 12 wBitCount,
    // 14 dwBytesInRes, 18 dwImageOffset
    int bytesInRes = BitConverter.ToInt32(icoBytes, 14);
    int imageOffset = BitConverter.ToInt32(icoBytes, 18);
    byte[] image = new byte[bytesInRes];
    Array.Copy(icoBytes, imageOffset, image, 0, bytesInRes);
    byte bw = icoBytes[6];
    byte bh = icoBytes[7];
    ushort planes = BitConverter.ToUInt16(icoBytes, 10);
    ushort bpp = BitConverter.ToUInt16(icoBytes, 12);
    if (planes == 0) planes = 1;
    if (bpp == 0) bpp = 32;
    IntPtr hMod = LoadLibraryExW(exePath, IntPtr.Zero, 2);
    if (hMod == IntPtr.Zero) return "LoadLibraryEx failed";
    string foundName = null;
    long foundId = 0;
    bool any = false;
    EnumResNameProc cb = delegate(IntPtr m, IntPtr t, IntPtr n, IntPtr l) {
      any = true;
      if (n.ToInt64() <= 65535) foundId = n.ToInt64(); else foundName = Marshal.PtrToStringUni(n);
      return false;
    };
    EnumResourceNamesW(hMod, (IntPtr)14, cb, IntPtr.Zero);
    FreeLibrary(hMod);
    if (!any) return "no RT_GROUP_ICON in exe";
    ushort newId = 1;
    byte[] grp = new byte[20];
    grp[2] = 1; grp[4] = 1;
    grp[6] = bw; grp[7] = bh;
    BitConverter.GetBytes(planes).CopyTo(grp, 10);
    BitConverter.GetBytes(bpp).CopyTo(grp, 12);
    BitConverter.GetBytes((uint)image.Length).CopyTo(grp, 14);
    BitConverter.GetBytes(newId).CopyTo(grp, 18);
    IntPtr hUpd = BeginUpdateResourceW(exePath, false);
    if (hUpd == IntPtr.Zero) return "BeginUpdateResource failed: " + Marshal.GetLastWin32Error();
    bool okIcon = UpdateResourceW(hUpd, (IntPtr)3, (IntPtr)newId, 0x0409, image, (uint)image.Length);
    int e1 = Marshal.GetLastWin32Error();
    IntPtr namePtr = foundName != null ? Marshal.StringToHGlobalUni(foundName) : (IntPtr)foundId;
    bool okGrp = UpdateResourceW(hUpd, (IntPtr)14, namePtr, 0x0409, grp, (uint)grp.Length);
    int e2 = Marshal.GetLastWin32Error();
    if (foundName != null) Marshal.FreeHGlobal(namePtr);
    bool end = EndUpdateResourceW(hUpd, false);
    return "icon=" + okIcon + "(e" + e1 + ") group=" + okGrp + "(e" + e2 + ") end=" + end;
  }
}
