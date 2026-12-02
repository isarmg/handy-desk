"""Describe the staged Windows payload and the objects MSI owns with it."""
from argparse import ArgumentParser
from hashlib import sha256
from pathlib import Path
from xml.etree import ElementTree as ET

WIX = "http://schemas.microsoft.com/wix/2006/wi"
FIREWALL = "http://schemas.microsoft.com/wix/FirewallExtension"
ET.register_namespace("", WIX)
ET.register_namespace("fire", FIREWALL)


def element(parent, name, **attributes):
    return ET.SubElement(parent, f"{{{WIX}}}{name}", attributes)


def identifier(prefix, path):
    digest = sha256(path.as_posix().casefold().encode("utf-8")).hexdigest()
    return f"{prefix}_{digest[:24]}"


def firewall(file, name):
    for protocol in ("TCP", "UDP"):
        ET.SubElement(file, f"{{{FIREWALL}}}FirewallException", {
            "Id": f"HandyDesk{name}{protocol}",
            "Name": f"Handy Desk {name} {protocol}",
            "Protocol": protocol.lower(),
            "Scope": "any",
            "Profile": "all",
        })


def host_service(component, file):
    element(
        file, "Shortcut", Id="HandyDeskShortcut", Directory="HandyDeskPrograms",
        Name="Handy Desk", WorkingDirectory="HandyDeskFolder", Advertise="yes",
    )
    element(component, "RemoveFolder", Id="RemoveHandyDeskPrograms",
            Directory="HandyDeskPrograms", On="uninstall")
    element(
        component, "ServiceInstall", Id="InstallHandyDeskHost",
        Name="Handy Desk Host", DisplayName="Handy Desk Host", Type="ownProcess",
        Start="auto", ErrorControl="normal", Arguments="--service", Vital="yes",
    )
    element(
        component, "ServiceControl", Id="ControlHandyDeskHost",
        Name="Handy Desk Host", Start="install", Stop="both", Remove="uninstall", Wait="yes",
    )
    firewall(file, "Host")


def write_payload(payload, output):
    root = ET.Element(f"{{{WIX}}}Wix")
    fragment = element(root, "Fragment")
    directory = element(fragment, "DirectoryRef", Id="HandyDeskFolder")
    group = element(fragment, "ComponentGroup", Id="PackagedPayload")
    directories = {Path("."): directory}

    def install_directory(path):
        if path not in directories:
            directories[path] = element(
                install_directory(path.parent), "Directory",
                Id=identifier("Folder", path), Name=path.name,
            )
        return directories[path]

    for source in sorted(payload.rglob("*")):
        if not source.is_file():
            continue
        path = source.relative_to(payload)
        component_id = identifier("Component", path)
        component = element(
            install_directory(path.parent), "Component", Id=component_id, Guid="*", Win64="yes",
        )
        file = element(
            component, "File", Id=identifier("File", path), Source=str(source), KeyPath="yes",
        )
        element(group, "ComponentRef", Id=component_id)
        if path == Path("handy-desk.exe"):
            host_service(component, file)
        elif path == Path("sunshine/sunshine.exe"):
            firewall(file, "Sunshine")

    ET.indent(root)
    ET.ElementTree(root).write(output, encoding="utf-8", xml_declaration=True)


def write_license(source, output):
    text = source.read_text(encoding="utf-8")
    text = text.replace("\\", r"\\").replace("{", r"\{").replace("}", r"\}")
    text = r"\par ".join(text.splitlines())
    output.write_text(r"{\rtf1\ansi{\fonttbl{\f0 Segoe UI;}}\f0\fs20 " + text + "}", encoding="ascii")


if __name__ == "__main__":
    parser = ArgumentParser(description=__doc__)
    parser.add_argument("payload", type=Path)
    parser.add_argument("authoring", type=Path)
    parser.add_argument("license_rtf", type=Path)
    args = parser.parse_args()
    write_payload(args.payload.resolve(), args.authoring)
    write_license(args.payload / "LICENCE", args.license_rtf)
