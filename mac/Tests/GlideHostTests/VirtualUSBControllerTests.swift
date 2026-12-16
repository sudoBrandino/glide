import Foundation
import GlideCore
import IOUSBHost
import Testing
@testable import glide_host

// GlideCore's USBCI constants (USBVirtualController.swift, kept free of IOUSBHost so glide-selftest
// can drive the logic) against the SDK's own, and the controller's behaviour without the
// entitlement.

@Suite struct VirtualUSBControllerTests {
    @Test func messageLayoutMatchesSDK() {
        #expect(MemoryLayout<IOUSBHostCIMessage>.size == 16)
        #expect(USBCI.controlValid == UInt32(IOUSBHostCIMessageControlValid))
        #expect(USBCI.controlNoResponse == UInt32(IOUSBHostCIMessageControlNoResponse))
        let m = IOUSBHostCIMessage(control: UInt32(IOUSBHostCIMessageTypeEndpointCreate.rawValue) | 3 << 8, data0: 0x8102, data1: 7)
        let g = USBCIMessage(control: m.control, data0: m.data0, data1: m.data1)
        #expect(g.type == USBCI.endpointCreate && g.status == 3 && g.deviceAddress == 2 && g.endpointAddress == 0x81)
    }

    @Test func messageTypesMatchSDK() {
        let pairs: [(UInt8, IOUSBHostCIMessageType)] = [
            (USBCI.controllerCapabilities, IOUSBHostCIMessageTypeControllerCapabilities),
            (USBCI.portCapabilities, IOUSBHostCIMessageTypePortCapabilities),
            (USBCI.portEvent, IOUSBHostCIMessageTypePortEvent),
            (USBCI.controllerPowerOn, IOUSBHostCIMessageTypeControllerPowerOn),
            (USBCI.controllerPowerOff, IOUSBHostCIMessageTypeControllerPowerOff),
            (USBCI.controllerStart, IOUSBHostCIMessageTypeControllerStart),
            (USBCI.controllerPause, IOUSBHostCIMessageTypeControllerPause),
            (USBCI.controllerFrameNumber, IOUSBHostCIMessageTypeControllerFrameNumber),
            (USBCI.portPowerOn, IOUSBHostCIMessageTypePortPowerOn),
            (USBCI.portPowerOff, IOUSBHostCIMessageTypePortPowerOff),
            (USBCI.portResume, IOUSBHostCIMessageTypePortResume),
            (USBCI.portSuspend, IOUSBHostCIMessageTypePortSuspend),
            (USBCI.portReset, IOUSBHostCIMessageTypePortReset),
            (USBCI.portDisable, IOUSBHostCIMessageTypePortDisable),
            (USBCI.portStatus, IOUSBHostCIMessageTypePortStatus),
            (USBCI.deviceCreate, IOUSBHostCIMessageTypeDeviceCreate),
            (USBCI.deviceDestroy, IOUSBHostCIMessageTypeDeviceDestroy),
            (USBCI.deviceStart, IOUSBHostCIMessageTypeDeviceStart),
            (USBCI.devicePause, IOUSBHostCIMessageTypeDevicePause),
            (USBCI.deviceUpdate, IOUSBHostCIMessageTypeDeviceUpdate),
            (USBCI.endpointCreate, IOUSBHostCIMessageTypeEndpointCreate),
            (USBCI.endpointDestroy, IOUSBHostCIMessageTypeEndpointDestroy),
            (USBCI.endpointPause, IOUSBHostCIMessageTypeEndpointPause),
            (USBCI.endpointUpdate, IOUSBHostCIMessageTypeEndpointUpdate),
            (USBCI.endpointReset, IOUSBHostCIMessageTypeEndpointReset),
            (USBCI.endpointSetNextTransfer, IOUSBHostCIMessageTypeEndpointSetNextTransfer),
            (USBCI.commandMax, IOUSBHostCIMessageTypeCommandMax),
            (USBCI.setupTransfer, IOUSBHostCIMessageTypeSetupTransfer),
            (USBCI.normalTransfer, IOUSBHostCIMessageTypeNormalTransfer),
            (USBCI.statusTransfer, IOUSBHostCIMessageTypeStatusTransfer),
            (USBCI.isochronousTransfer, IOUSBHostCIMessageTypeIsochronousTransfer),
            (USBCI.link, IOUSBHostCIMessageTypeLink),
        ]
        for (ours, sdk) in pairs { #expect(UInt32(ours) == sdk.rawValue) }
    }

    @Test func statusSpeedAndLinkMatchSDK() {
        #expect(UInt32(USBCI.Status.success.rawValue) == IOUSBHostCIMessageStatusSuccess.rawValue)
        #expect(UInt32(USBCI.Status.offline.rawValue) == IOUSBHostCIMessageStatusOffline.rawValue)
        #expect(UInt32(USBCI.Status.endpointStopped.rawValue) == IOUSBHostCIMessageStatusEndpointStopped.rawValue)
        #expect(UInt32(USBCI.Status.stallError.rawValue) == IOUSBHostCIMessageStatusStallError.rawValue)
        #expect(UInt32(USBCI.Status.error.rawValue) == IOUSBHostCIMessageStatusError.rawValue)
        #expect(UInt32(USBCI.Speed.full.rawValue) == IOUSBHostCIDeviceSpeedFull.rawValue)
        #expect(UInt32(USBCI.Speed.low.rawValue) == IOUSBHostCIDeviceSpeedLow.rawValue)
        #expect(UInt32(USBCI.Speed.high.rawValue) == IOUSBHostCIDeviceSpeedHigh.rawValue)
        #expect(UInt32(USBCI.LinkState.u0.rawValue) == IOUSBHostCILinkStateU0.rawValue)
        #expect(UInt32(USBCI.LinkState.u3.rawValue) == IOUSBHostCILinkStateU3.rawValue)
        #expect(UInt32(USBCI.LinkState.disabled.rawValue) == IOUSBHostCILinkStateDisabled.rawValue)
    }

    @Test func capabilityFieldsMatchSDK() {
        let caps = USBCI.capabilities(ports: 8)
        #expect(UInt32(caps[0].control) & UInt32(IOUSBHostCICapabilitiesMessageControlPortCount) == 8 << IOUSBHostCICapabilitiesMessageControlPortCountPhase)
        #expect(caps[0].data0 & UInt32(IOUSBHostCICapabilitiesMessageData0CommandTimeoutThreshold) == 2 << IOUSBHostCICapabilitiesMessageData0CommandTimeoutThresholdPhase)
        #expect(caps[0].data0 & UInt32(IOUSBHostCICapabilitiesMessageData0ConnectionLatency) == 3 << IOUSBHostCICapabilitiesMessageData0ConnectionLatencyPhase)
        #expect(caps[3].control & UInt32(IOUSBHostCIPortCapabilitiesMessageControlPortNumber) == 3 << IOUSBHostCIPortCapabilitiesMessageControlPortNumberPhase)
        #expect(Int(IOUSBHostCIDoorbellEndpointAddressPhase) == 8 && Int(IOUSBHostCICommandMessageData0EndpointAddressPhase) == 8)
        #expect(Int(IOUSBHostCINormalTransferData0Length) == 0x0FFF_FFFF)
        #expect(UInt64(IOUSBHostCISetupTransferData1wLengthPhase) == 48)
    }

    /// Unit tests run unsigned (or ad hoc): no entitlement, so no controller, and a clean reason.
    @Test func withoutTheEntitlementThereIsNoController() {
        guard !VirtualUSBController.entitled else { return }
        #expect(VirtualUSBController.status == .notEntitled)
        switch VirtualUSBController.start(queue: DispatchQueue(label: "test"), log: { _ in }) {
        case .success: Issue.record("a controller without the entitlement")
        case let .failure(e): #expect(e.description.contains(VirtualUSBController.entitlement))
        }
    }
}
