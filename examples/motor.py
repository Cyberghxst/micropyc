# Potenciómetro en RA0 controla la velocidad de un motor DC (o el
# brillo de un LED) con PWM en RC2: el valor del ADC (0..255) va
# directo a duty_u8, sin cuentas. Ojo: el pin del PIC NO puede
# alimentar el motor; usa un transistor (con su diodo en paralelo
# al motor) o un driver, y el LED con su resistencia.
from machine import ADC, PWM, Pin
import time

sensor = ADC(Pin("RA0"))
motor = PWM(Pin("RC2"), freq=1000, duty_u8=0)

while True:
    valor = sensor.read()
    motor.duty_u8(valor)
    time.sleep_ms(20)
