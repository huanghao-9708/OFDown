"""WiX 3 per-user MSI. Reuse stable component keys across minor releases."""
import hashlib
import subprocess
import uuid
import xml.etree.ElementTree as ET
from pathlib import Path

NAMESPACE = uuid.UUID("6764d31c-57c6-4046-9a84-4179b915739c")
WIX = "http://schemas.microsoft.com/wix/2006/wi"


def token(rel):
    return hashlib.sha256(rel.as_posix().encode()).hexdigest()[:20]


def guid(name):
    return str(uuid.uuid5(NAMESPACE, name)).upper()


def create(wix, stage, output, version):
    root = ET.Element("Wix", xmlns=WIX)
    fragment = ET.SubElement(root, "Fragment")
    folders = {stage: ET.SubElement(fragment, "DirectoryRef", Id="INSTALLFOLDER")}
    files = {}
    for path in sorted(stage.rglob("*")):
        rel = path.relative_to(stage)
        if path.is_dir():
            folders[path] = ET.SubElement(folders[path.parent], "Directory",
                                          Id="D" + token(rel), Name=path.name)
        elif path.is_file():
            files[path] = "MainExe" if rel.as_posix() == "OFDown.exe" else "F" + token(rel)
    group = ET.SubElement(ET.SubElement(root, "Fragment"), "ComponentGroup", Id="AppFiles")
    cleanup = set()
    for path, identifier in files.items():
        relative = path.relative_to(stage)
        key = "C" + token(relative)
        component = ET.SubElement(folders[path.parent], "Component",
                                   Id=key, Win64="yes", Guid=guid(relative.as_posix()))
        ET.SubElement(component, "File", Id=identifier, Source=str(path), Name=path.name)
        ET.SubElement(component, "RegistryValue", Root="HKCU", Key=r"Software\OFDown\Installer",
                      Name=key, Type="integer", Value="1", KeyPath="yes")
        for parent in path.parents:
            if parent not in folders or parent in cleanup:
                break
            cleanup.add(parent)
            folder_id = folders[parent].get("Id")
            ET.SubElement(component, "RemoveFolder", Id="Remove" + folder_id,
                          Directory=folder_id, On="uninstall")
        ET.SubElement(group, "ComponentRef", Id=key)
    work = stage.parent
    ET.ElementTree(root).write(work / "files.wxs", encoding="utf-8", xml_declaration=True)
    repo = Path(__file__).resolve().parents[1]
    subprocess.run([wix / "candle.exe", "-nologo", "-arch", "x64",
                    "-dVersion=" + version, "-dProductId=" + guid("OFDown-" + version),
                    "-dIcon=" + str(repo / "ui/ofdown.ico"), repo / "scripts/installer.wxs",
                    "files.wxs"], cwd=work, check=True)
    subprocess.run([wix / "light.exe", "-nologo", "-spdb", "-out", output,
                    "installer.wixobj", "files.wixobj"], cwd=work, check=True)
    # Inspection only. No live installation or changes to HKCU.
    unpack = work / "unpack"
    subprocess.run([wix / "dark.exe", "-nologo", "-x", unpack, output,
                    "-o", work / "tables.wxs"], cwd=work, check=True)
    for src, file_id in files.items():
        dest = unpack / "File" / file_id
        if not dest.is_file() or src.read_bytes() != dest.read_bytes():
            raise ValueError(f"MSI payload differs for {src.name}")
    print("Verified MSI payload and file count", len(files))
