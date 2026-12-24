# Makes a disc image from a folder with the part of Windows that Explorer uses to burn discs.
# $Systems: 1 for ISO 9660, 2 for Joliet, 4 for UDF, or a sum of these.
param($Folder,$Out,[int]$Systems,[int]$Udf=0x102)
$ErrorActionPreference='Stop'
Add-Type -TypeDefinition @'
using System; using System.IO; using System.Runtime.InteropServices; using System.Runtime.InteropServices.ComTypes;
public static class Img { public static void Save(object o, string path) { var s=(IStream)o; var b=new byte[65536]; IntPtr n=Marshal.AllocHGlobal(4);
 using (var f=File.Create(path)) { while(true){ s.Read(b,b.Length,n); int c=Marshal.ReadInt32(n); if(c==0)break; f.Write(b,0,c);} } Marshal.FreeHGlobal(n);} }
'@
$i=New-Object -ComObject IMAPI2FS.MsftFileSystemImage
$i.FileSystemsToCreate=$Systems
if($Systems -band 4){$i.UDFRevision=$Udf}
$i.VolumeName='ZIPIT'
$i.Root.AddTree($Folder,$false)
[Img]::Save($i.CreateResultImage().ImageStream,$Out)
