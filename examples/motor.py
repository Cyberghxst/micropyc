# A potentiometer on RA0 controls the speed of a DC motor (or the
# brightness of an LED) with PWM on RC2: the ADC value (0..255)
# goes straight to duty_u8, no math needed. Note: the PIC pin
# cannot power the motor; use a transistor (with its diode across
# the motor) or a driver, and a resistor for the LED.
from machine import ADC, PWM, Pin
import time

sensor = ADC(Pin("RA0"))
motor = PWM(Pin("RC2"), freq=1000, duty_u8=0)

while True:
    value = sensor.read()
    motor.duty_u8(value)
    time.sleep_ms(20)
