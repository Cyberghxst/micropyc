# A potentiometer (or LDR) on RA0 lights a 4-LED bar according to
# the value read: read() returns 0..255 (0 = 0 V, 255 = VDD)
from machine import ADC, Pin
import time

sensor = ADC(Pin("RA0"))
led1 = Pin("RB0", Pin.OUT)
led2 = Pin("RB1", Pin.OUT)
led3 = Pin("RB2", Pin.OUT)
led4 = Pin("RB3", Pin.OUT)

while True:
    value = sensor.read()
    if value > 192:
        led1.on()
        led2.on()
        led3.on()
        led4.on()
    elif value > 128:
        led1.on()
        led2.on()
        led3.on()
        led4.off()
    elif value > 64:
        led1.on()
        led2.on()
        led3.off()
        led4.off()
    elif value > 16:
        led1.on()
        led2.off()
        led3.off()
        led4.off()
    else:
        led1.off()
        led2.off()
        led3.off()
        led4.off()
    time.sleep_ms(100)
