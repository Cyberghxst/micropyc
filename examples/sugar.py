# sugar.py - default arguments, @property and f-strings.
#
# Sensor.percent is a property: reading it runs the getter,
# which converts the ADC reading to a percentage. The report
# function has default arguments, so it can be called with
# no arguments, by position, or by keyword. The f-string in
# print streams the exact digits over the UART (9600 baud,
# RC6 TX / RC7 RX, TTL levels through a USB-to-serial adapter).

from machine import ADC, Pin
import time


class Sensor:
    def __init__(self, adc, scale=100):
        self.adc = adc
        self.scale = scale
        self._offset = 0

    @property
    def percent(self):
        # read_u16() is 0..1023; scale defaults to 100 (%).
        return self.adc.read_u16() * self.scale // 1023 + self._offset

    @property
    def offset(self):
        return self._offset

    @offset.setter
    def offset(self, value):
        self._offset = value


led = Pin("RB0", Pin.OUT)
sensor = Sensor(ADC(Pin("RA0")))
sensor.offset = 0


def report(times=1, wait=500):
    for i in range(times):
        print(f"level: {sensor.percent}%")
        led.toggle()
        time.sleep_ms(wait)


while True:
    report(wait=250)
